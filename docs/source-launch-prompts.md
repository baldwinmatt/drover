# Map launch prompts

A map launch keeps three inputs separate: required map/ticket instructions, effective workflow or saved launch instructions, and an optional one-time owner task. The confirmation shows the complete initial task sent to the pane. Editing any source launch field invalidates the confirmation. A changed source or workflow also fails server revalidation before a new claim.

Selecting a workflow fills its effective instructions. Editing them selects a one-time replacement automatically; clearing them intentionally supplies an empty override. Switching workflows keeps an explicit replacement and the owner task. Choosing “Use workflow instructions” resets the instructions field to the selected template/default. None of these edits saves the workflow.

An empty owner task leaves the required context in place. The existing task/instructions size and whitespace validation still applies. Unknown launch or delivery results are reconciled by the existing request ID, never automatically submitted again.

Run/claim/map/ticket identifiers are bootstrap metadata in the generated run-scoped MCP configuration and its initialize instructions. They are validated against that MCP run and never prepended to the confirmed pane task at delivery. Local Claude, Codex and OpenCode configurations and the existing remote Claude configuration carry the same context. This proves configuration/protocol behavior; it does not claim that an upstream client/model has consumed or acted on those instructions. The identifiers grant no additional tool authority.

## Owner-decision tickets

A ticket marked `Owner decision: yes` is dispatchable with the normal single confirmation. The confirmation shows an "owner-decision ticket" notice, and the generated task adds a paragraph saying the ticket is an owner decision: the agent discusses and proposes an answer in its pane (the question channel is available) but must not edit the ticket's status or record its answer. The owner records the decision through the existing Record decision form, which stays available while a run holds the claim. The run has ordinary run authority and agent-origin input carries no owner authority.

Starting a run leaves the ticket's single "needs your decision" Needs-you item and its age (`decision_since_ms`) unchanged; its card lists the linked run, and the run's own attention items surface independently. Only a recorded decision, or an archived or detached map, removes the item.

## Build commander launch

`POST /api/source-launches/preview` with `{"request": {"kind": "commander", "map_id": …}, "options": …}` previews the map's [build commander](maps-and-documents.md#build-commander); `POST /api/source-launches` launches that preview like any other source launch. The task is the embedded skill and its two references, named for this map, plus the optional owner task, all within the task size limit. The preview is bound to the map revision, so a change to the map or its tickets needs a new one.

## Batch preview

`POST /api/source-launches/batch-preview` previews up to 8 frontier tickets of one map (a fixed constant; no select-all) for one destination workstream, returned in ascending ticket number. Each row is an ordinary single-ticket preview with its own ticket digest, or the reason that ticket is not dispatchable; previewing claims nothing. The only per-row override is a prompt appended to the generated task; the CLI, model and workstream are shared by the batch. Live-run counts per host are information only: runs waiting on the owner are shown separately and nothing is capped by them.

Claiming one ticket changes the map revision that every sibling preview carries, so each row is re-derived just before it launches (`POST /api/source-launches/batch-row`, then the ordinary single launch with that fresh preview and a `{batch_id}-{ticket:02}` request ID). The row proceeds only when its own ticket digest, eligibility and effective settings still match; otherwise the request fails with "changed since preview". Changes to other tickets are tolerated.

## Batch launch from the browser

After the single confirmation the browser launches the batch one row at a time, in ascending ticket number, each through the ordinary single-ticket launch. There is no hub-side batch job and no schema change: the batch ID exists only in the browser and inside each request ID, and no run field carries it. Each row's one-use authentication admission is requested just before that row launches, so a refused admission fails only that row, before launch.

Every row ends in exactly one state:

- **started**: the launch was accepted. A started run is never rolled back by a later row. A run the hub accepted that then failed after its Herdr attempt also ends as started: it has a run record and an open-run link, and its row says "The run was accepted and then failed" with the reason. This keeps exactly seven states and never calls an accepted run a failure before launch.
- **already started**: a live Drover run of this map holds the ticket with Drover's own claim, started elsewhere before this row's turn. A finished or archived earlier run, an external claim, or a claim with no matching run never counts; those rows stay "changed since preview" or "not started" with the reason.
- **claim refused**: the ticket claim was refused; nothing launched.
- **changed since preview**: the row's own ticket or effective settings changed after the preview. Changes to other tickets are tolerated.
- **not started**: the row was not attempted: it was not eligible at preview, or the batch stopped, or the tab closed.
- **failed before launch**: the row was refused or its admission was declined before anything launched, or its run failed with proof that no agent start was attempted or accepted (the run's `no_herdr_launch_attempt` or `start_refused_before_input` flag, a Preparing or Claimed stage, or the hub's pre-Herdr wording). A released claim is not proof, because the hub releases the claim of any failed map run. A failed accepted run without that proof is shown as started and then failed, the safe and truthful side since a run record exists. Known limitation: the status reply serialises those flags only when true and the stage may already read Released, so a pre-launch failure that carries neither flag nor a known phrase is shown as started and then failed.
- **outcome unknown**: the launch reply was lost or the claim outcome is uncertain. The request is never resent; the read-only launch status settles it.

A failed row never stops the batch. It stops, with every remaining row "not started", only on lost authentication, an unreachable hub, or an unknown outcome that leaves a shared resource uncertain. Closing or reloading the tab stops the batch: rows it had not attempted become "not started" and a reload reconciles the rest read-only. Owner-decision tickets are selectable but never checked by default, and each row shows a warning that the agent cannot record the decision.
