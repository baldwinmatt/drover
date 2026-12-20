# Maps and document runs

Configure a project's checkout on its execution host, optionally choose a default workstream, then register a checkout-relative `map.md` on the project page. The map appears beneath the project. The registered host and checkout are authoritative; copies elsewhere are ignored. Use **Update authoritative map location** to change that source without changing the map ID.

## Ticket format

The map's sibling `issues/` directory contains numbered Markdown tickets. Metadata precedes the first `##` section:

```markdown
# Choose an approach
Type: task
Status: open
Blocked by: 01, 02
Owner decision: yes
```

`Type` accepts `build`, `task`, `research`, `prototype`, or `grilling`. `Status` is `open`, `claimed`, or `resolved`; the `Status:` key and these values are case-sensitive (`Resolved` is not `resolved`), and the value is trimmed of surrounding whitespace before it is matched. `Blocked by` is optional. Add `Owner decision: yes` only when the owner must supply the answer directly; such a ticket can still be dispatched with a warning (see Dispatch), and grilling and prototype work can use agent runs.

## The map's Needs you item

Every nonempty frontier contributes one counted map item to **Needs you**, including direct owner decisions. The item inherits the project's priority, appears at `next` or `now`, and opens the map. Its age starts when the frontier becomes nonempty, survives membership, priority changes and temporary source failures, and resets only after a verified empty frontier. An owner-decision ticket that a Drover run has claimed keeps its item and its age; only a recorded decision, or an archived or detached map, removes it. Source failures replace the count with one source problem at the retained age. Project archive suppresses the item; restore recomputes its eligibility.

## Recording a decision

Recording a decision writes its Answer and a context link in the map. The browser retains the original answer/request ID until both writes are confirmed, including across reload or a lost reply. Each saved decision shows its original host, spoke and canonical source and stays bound to that registration, including across tabs. Retry it to complete a partial write without duplicating its Answer or link. A structured source-side no-write refusal cancels that request before restoring an editable answer for fresh review; transport errors and timeouts retain the original request. Changing the source authority never redirects a pending answer. Editing only the default workstream or an alias that resolves to the same canonical source preserves decision authority; dispatch still revalidates its destination. After a genuine source move, old saved answers remain frozen and a separate blank form accepts a new, explicitly entered answer for the current source. Drafts and completion cleanup are scoped to their source authority. Saved answers remain visible if the current source no longer contains their original ticket. Map registration and decisions do not require a workstream; dispatch requires an explicit destination or a map default.

## Size limits and unreadable tickets

Each map and ticket source may be up to 128 KiB (the reported 93,399-byte ticket fits). The same limit applies to reads, claims, decisions and launch preparation, and Drover never truncates a source to fit. One map read also has a hard 4 MiB total across the bytes it actually reads from the map and its tickets; a ticket over 128 KiB is detected from its size and is never read, so it costs none of that total. A ticket that is too large, not UTF-8 text, or that no longer fits the total is shown as `unreadable` with its filename and reason. It is never dispatchable, its content is not edited, and every ticket that names it in `Blocked by` stays blocked, even if the cut ticket was resolved: unavailable metadata is never treated as unblocked. Other tickets keep loading and stay dispatchable only while their own source, claim state and blockers are all freshly read. The total is spent in filename order, so a ticket is cut when it no longer fits what the earlier tickets left; a smaller ticket later in the order can still fit, and which tickets are cut changes as sizes change.

A ticket within 128 bytes of the limit is shown as too close to the limit to claim, because the claim marker could not be written. A ticket that already holds a claim or a begun decision and then grows past the limit stays releasable and completable: Release and decision completion read it up to a 1 MiB recovery ceiling and only ever write a file no larger than the one they read. A grown ticket whose first 8 KiB still shows a held claim stays in the `claimed` group (marked unreadable) so the claim reminder keeps showing; past the ceiling Release reports an error telling you to remove the claim line, while an unreadable ticket that never held the claim releases as a plain no-op. An unreadable ticket keeps the last title seen at its path, and retires with it, so a different ticket that later takes its number is reconciled; an unreadable ticket that returns neither starts nor clears a reconciliation.

### An invalid `Status` isolates that one ticket

 A ticket whose `Status` is not `open`, `claimed` or `resolved` (for example `closed`) is shown as `unreadable` with a reason that names the file, the rejected value and the supported values (`unreadable: ticket 02-restore-candidate-ci.md: invalid ticket status "closed"; supported statuses are open, claimed, resolved`). Its last-known state is not shown or trusted: it is no longer a frontier row, offers no **Start agent run**, **Record decision** or claim, and its source is never edited. An unrecognized status is never read as resolved, so every ticket that names it in `Blocked by` stays blocked ("blocked by unreadable ticket N"), and so do their dependents. Tickets whose own source, claim state and blockers read cleanly stay dispatchable, and the map is not marked unavailable. Correct the `Status` line and refresh: the row and everything behind it are recomputed from the file. The ticket keeps the last title Drover saw at its path, and a run or decision already recorded against it is kept. A `Drover claim:` line on such a row is shown only when it sits in the header (before the first `## ` heading) and its token is at most 100 bytes; otherwise the row simply shows no claim. A ticket whose invalid `Status` comes with a missing or oversized title (over 500 bytes) is not isolated: the title is parsed before the status is judged, so that ticket fails the whole read and the last valid snapshot is kept marked unavailable; fix the title first. This is the only malformed-metadata case that is isolated; a missing blocker, an unsafe source (symlink, special file) or any other malformed ticket (an unsupported `Type`, a bad `Blocked by`, `Owner decision` or `Review before close` value, a missing `Status` or `Type`) still fails the whole read and keeps the last valid snapshot marked unavailable.

### Mixed versions

Carrying the last real title for an oversized or unreadable row relies on a `placeholder_title` marker that the map reader sets on the row. The field is additive. A hub that reads maps through an older source worker or spoke never receives it, so while the hub is newer than that worker or spoke such a row keeps the generic placeholder title (`Ticket N (file) ...`) instead of the last real one. The state is otherwise correct, claims included, and the title returns once the worker or spoke is upgraded (`python3 tools/upgrade-spoke.py user@host path/to/drover` for a spoke). An older hub ignores the field.

## Reading the map

The map opens with the frontier first: every open, unblocked, unclaimed ticket, including direct owner decisions, which are dispatchable with a warning. Claimed, blocked and resolved tickets have separate counted groups. Group disclosure preferences persist per map in this browser, with an in-memory fallback when storage is unavailable. Under the heading, resolved/total and numerically ordered frontier numbers describe the last valid snapshot; an empty frontier shows **Frontier: none**.

The map refreshes periodically and has a **Refresh map** button. Failed or invalid reads retain the last valid snapshot and timestamp, mark it unavailable, and disable dispatch. The last valid progress and frontier summary remains marked stale; those cached counts never authorize dispatch. Removed ticket numbers are reserved until the map source returns them. The map source is authoritative: when a removed number returns as a different ticket, the map refreshes with the new tickets and is never marked unavailable for it. If no run or recorded decision was started against the old ticket, the reservation simply lifts. If one was, the old history is kept and not rebound, the ticket page names the old and new ticket, and dispatch and decisions stay off for that ticket only until you press **Accept new ticket N**. Other tickets are unaffected. To lift a reservation for a number that has not returned, press **Allow reuse of ticket N** on the map page. Ticket title and filename changes keep the same number's identity. The resolved map location is pinned too. If an unchanged alias resolves to another file, refreshes and default-workstream edits retain the original pin and mark the map unavailable. Choose the new checkout-relative source path in **Update authoritative map location** to accept that location; choosing another alias for the same canonical file preserves its authority.

## Archive, restore and detach

Two owner actions manage a registered map. Both change only the hub's records: they never read, edit or delete the source file, never touch a pane, ticket or claim in the source, and work when the source is unavailable, missing, on an offline host or remote through a spoke.

- **Archive** is reversible. The map stops refreshing, leaves **Needs you**, and cannot dispatch or record decisions, and it moves under **Archived maps** on its project page. Its snapshot, claims, runs and attachments are kept. **Restore** re-reads the source and recomputes the frontier; if the read fails the map is still restored and shows the source problem.
- **Detach** is permanent. The registration is removed and its source file is kept. Runs, attachments and ledger events stay, and each run's map link reads **detached map: <title>**, so nothing can rebind to a later registration. Claims that finished runs still held are released in Drover's records only (the ticket is not edited) and the ledger records that. Registering the same source again creates a new map with a fresh ID and empty retired-number and retired-ticket memory; the old ID can never be registered again.

Each action writes an owner ledger event: `map_archived` and `map_restored` for archive and restore, `map_detached` for detach, and `map_claim_released` for each finished run whose claim detach released in Drover's records.

Each action shows a preview first: the source path, the number of linked runs, attachments and held claims, and a statement that the source file is not touched. The preview is bound to the map's `registration_revision`; if the registration changes before you confirm, the action is refused and needs a new preview. One confirmation applies the action. Archive and Detach are refused while any linked run is live or an owner decision is unsettled (sending or uncertain), because an archived map cannot reconcile it; the preview lists what blocks it. While a map is archived nothing writes its source, so a failed run's pending claim release and an exited run's claim reminder wait until **Restore**. After a Detach, a ticket Drover held a claim on stays `claimed` in the source until you free it there. Registering a source that already has an archived registration is refused and points at **Restore**.

## Dispatch

Choose **Start agent run** on an eligible frontier ticket to preview its workstream, host, workflow, CLI, model and final instructions, then **Claim and dispatch**. Every supported ticket type can start an agent run, including one that declares `Owner decision: yes`: the preview shows an owner-decision notice, the normal single confirmation applies, and the generated prompt tells the agent to discuss and propose but not to edit the ticket status or record the answer. **Record decision** is secondary for agent work and primary for a direct owner decision; it writes an open, unblocked, unclaimed ticket, or an owner-decision ticket claimed by a linked Drover run of that map (the claim line is then removed), after checking the displayed source revision again. A claim Drover cannot tie to a run of the map, such as an external or stale one, is refused and left untouched: clear it in the source first. The exact source revision is checked again; an authoritative file-locked claim is committed before Herdr starts anything. External claims and blocked tickets have no dispatch action. A fresh run is used; conversation forks are not advertised in the currently verified interactive modes.

The run receives a targeted Wayfinder invocation with the authoritative map path and exact ticket, plus the Drover reporting/question instructions. The run and ticket are linked, but run completion does not resolve a ticket automatically.

A confirmed failure to start releases only that dispatch's claim token. Drover's background sweep keeps retrying the release. Archiving such a failed run does not retry or perform it: Archive lists the held claim as the `map_claim` warning (`claim_release_pending` in the run summary), keeps the claim on the archived run and does not edit the map, so the ticket stays claimed until the release succeeds or you free it there. An uncertain launch retains the claim and is never automatically repeated. Interrupted pre-launch intents recover as confirmed non-launches, and their own claims are released when the authoritative host is reachable. A lost browser response offers **Check accepted run**, then an explicit same-ID retry if the hub never accepted it. Independent browser tabs keep separate recovery records.

### For agents: claiming a ticket

Local Wayfinder callers use the same cooperative claim operation:

```sh
drover tracker show --checkout /absolute/checkout --map .scratch/feature/map.md
drover tracker claim --checkout /absolute/checkout --map .scratch/feature/map.md --ticket 3 --token unique-dispatch-id
drover tracker release --checkout /absolute/checkout --map .scratch/feature/map.md --ticket 3 --token unique-dispatch-id
```

Claim writers must use this operation so maps sharing the same canonical issues directory serialize their writes. Normal external edits are detected on refresh and rechecked before claim. Source reads are bounded to regular UTF-8 Markdown files within the checkout; symlink escapes and non-regular files are refused. Only a token's matching claim can be released. Release also writes a durable per-token cancellation under the same lock, so a late timed-out claim worker cannot reacquire it. Locks and cancellation files live in Git-ignored `.drover-planning` directories. Older cancellation sidecars beside the map remain recognized; preserve both forms while a worker could remain in flight.

## Documents

### For owners

Attach a managed-host Markdown/text file or readable document URL in **Docs**, then choose **Start from document**. A URL attached under **Links** offers **Start an agent on this**, which starts the same kind of run. Docs and links in the rail open their detail page on the right. A workstream attachment defaults to its workstream; a project attachment uses the project's configurable default workstream. Managed files default to their source host and cannot silently launch on another host. URLs use normal host selection. Workflow and launch overrides apply, and the confirmed run retains the effective settings and source attachment revision.

File preflight runs on the selected execution host and surfaces missing, inaccessible or non-text files before launch, including extensionless and uppercase-named text files. URL preflight checks syntax and embedded-credential safety; access remains unverified until the selected agent reads it using its own available permissions and connectors. Anonymous hub access does not establish agent access. The file-backed source operations also run through the verified spoke transport. Changing a registered spoke or session cannot redirect an old source preview or control request to a replacement host.

### For agents: document runs

The agent reads the prose and accessible open comments, reports `Ready for instructions: <TL;DR>` through `drover_report_status`, and asks for direction through `drover_ask_question`. If reading fails later, it reports `Couldn't read document: <reason>` and asks for help. 

Full document/comment contents stay at the source. The private run keeps its instructions and the agent's short read summary. The ledger records source links, launch outcomes and only the fixed document-read outcome `read` or `unreadable`.

## Dependency graph

A map page shows its tickets as a dependency graph above the frontier, claimed, blocked and resolved lists. It is drawn from the `Blocked by:` edges already in the map snapshot (`blockers` on each ticket); there is no new endpoint and no second state store. Columns are layers: tickets with no blockers come first and each ticket sits one column after its latest blocker, so fan-out, fan-in and parallel tickets line up. Solid edges lead from a resolved blocker, dashed edges from an unresolved one. The graph redraws with the page on every map refresh, without a reload.

Every node carries an icon and a text label as well as its colour: Done (✓), In progress (▶, with the linked run's status), Ready (●), Needs your decision (◆), Waiting (⏸), Problem (⚠) and Missing ticket (?). The status comes from the map and its claims; the run status comes from the linked run, which Herdr verifies. A node links to the run that holds its claim as `#run:<id>` (for a ticket without a claim, its most recent linked run); a claim Drover cannot tie to a run reads "claimed outside Drover". The graph and each node are keyboard tab stops; ticket titles are escaped.

A cycle (tickets that block each other, or one that blocks itself) is drawn with dotted edges and a notice names the tickets, since none of them can start. A blocker that is not in the map makes the source unreadable, so the page keeps the last valid snapshot and shows the source problem as before; if a snapshot ever names one, the graph draws a "Missing ticket" node and says so. Review and merge-gate states (in review, fixing round n, done with minors) are not shown: they are not recorded in the map.
