# Archive, restore and delete

**Archive** is one action for a run, a workstream or a project. It changes Drover's records only: it never sends input to an agent, closes a pane, or releases or edits a map ticket, and it preserves artifacts and history. To stop a run's process, use [Exit](run-controls.md#exit-closes-the-pane).

## Archive a run

Archive is an explicit owner action available on any run that is not archived. There is no refusal and no second path (no "Archive anyway" or "Archive unverified"): Drover lists what archiving leaves behind as **warnings**, and you confirm the whole list in the same action. Nothing changes until you do. A run with nothing to warn about archives immediately.

The warnings, each with a fixed code:

| Code | Left behind |
|---|---|
| `live_pane` | The run's pane is still open. Archive does not close it. |
| `pane_identity_unclear` | The recorded pane now holds something Drover cannot match to this run. |
| `host_unreachable` | Drover could not read the host's state, so cannot prove the process is gone. |
| `target_changed`, `session_unreachable`, `spoke_unreachable` | The recorded Herdr session or spoke cannot be verified (see [Runs whose process cannot be verified](#runs-whose-process-cannot-be-verified)). |
| `launch_unproven` | The launch failed or its outcome is unknown, and Drover cannot prove no agent started. A failed launch with recorded proof that nothing started has no warning. |
| `unfinished` | The run has not reported completion (a finished run that has not reported is "gone, not finished"). |
| `open_question`, `saved_answer` | Open questions, or saved answers the agent has not retrieved. |
| `pending_approval` | A native approval or an unsettled control request is open. |
| `uncertain_input` | Input whose delivery is unknown. |
| `map_claim` | The run holds a ticket claim. The claim stays held and the map file is not edited, and the background release sweep skips the archived run until Restore; free the ticket in the map yourself. |

Open questions, approvals and uncertain input stay recorded on the archived run and leave the attention queue. **Restore** returns the run with all of them as they were. A saved answer is not delivered while the run is archived.

Archive reads host state only: for a local run, one read-only snapshot, and for a run on an unreachable host or spoke, no call at all. It always sends nothing to a pane.

The ledger event `run_archived_unverified` records every override: the fixed codes you confirmed, plus the recorded session, the current target and the probe result when the process could not be verified. It never stores pane contents, prompts or question text. A run archived with no warning records `run_archived`.

**Exit** archives the run itself after a verified exit. The exit shows the process is gone, so only an unreported completion is confirmed for you; a held ticket claim, open questions, approvals and uncertain input are not, and the run stays exited and un-archived with the reason shown (see [Exit closes the pane](run-controls.md#exit-closes-the-pane)). Exit stays a separate action.

Finished runs appear in a collapsed counted group. Archived runs are hidden behind **Archived (n)** with **Restore**. Group preferences persist in this browser. Enable **Include archived** to find archived run names in the rail.

### For agents

Report completion with `drover_report_status({"message":"Finished the task","completed":true})`. Ordinary progress reports clear that completion marker. For the `completion_outcome` argument that auto-close needs, see [auto-close](auto-close.md).

## Archive several runs

On **All agent runs**, tick runs and choose **Archive selected…**. The header box selects the shown runs only; **Select all N matching runs** then adds every unarchived run that matches the current search, including runs not loaded, as of that click. Selected runs stay selected when a search hides them, and the page says how many are not shown.

One summary lists every warning, grouped by run, before anything changes. Confirming archives each run whose warnings are exactly the ones listed, by the same checks as [a single archive](#archive-a-run). A run whose warnings have since been added, removed or reworded is not archived; its new warnings are listed for you to confirm again. The result names the runs that were archived and those that were not, with the reason.

Unlike a workstream or project archive, this is not atomic.

## Sort all agent runs

Click a column header on **All agent runs** to sort, again to reverse, and a third time to return to newest first. The hub orders every retained run, not only the loaded ones. **Latest report** orders by when the report arrived; runs that never reported come last in either direction. The order lasts until the page is reloaded.

## Archive a workstream or project

Archive and restore are available on workstreams and projects. Archive lists the warnings of every run in the scope that is not already archived, grouped by run, and you confirm the whole list in the same action. If any warning is left unconfirmed, nothing is archived.

- A project archive cascades atomically. Restore restores only children archived by that action, preserving earlier individual archives. Restore a parent before its children.
- Every run archived with warnings keeps its own record of what was confirmed, so each one shows its own banner and ledger event.
- Archived work stays out of the default rail, filter and attention queue, and cannot launch, adopt or dispatch new runs.
- Enable **Include archived** to find it. History, claims and source files stay intact.

## Runs whose process cannot be verified

When Drover cannot prove that a run's process is gone, Archive lists the reason and the evidence as a warning. This happens when:

- the recorded Herdr session is not the host's current target (for example a run recorded on `drover-demo` after the hub moved to `default`): `target_changed`,
- the recorded session is the current target but Herdr reports `server_not_running`: `session_unreachable`,
- the remote host's spoke is gone, rebound or disconnected: `spoke_unreachable`, or
- Herdr cannot be read: `host_unreachable`.

What it does:

- Evidence is read-only: one `herdr --session <recorded> api snapshot`. A remote run with a gone spoke is shown as "not checked: spoke unreachable" and makes no remote call. If the recorded session still shows the run's pane, that is the `live_pane` warning.
- The run page and the project and workstream pages list the run, the reason, the evidence and the warnings before any click. The confirmation says a process may still be running; a persistent "Archived unverified" banner stays on the archived run and on any archived containing workstream or project.
- Restore returns the run to its unverified state: the stale notice and the banner come back, and archiving it again lists the warning again.
- Permanent deletion still requires archive first. The deletion preview lists runs archived with an unverified process (their processes are not stopped by deleting records) and held ticket claims.

To stop the process, use [**Exit**](run-controls.md#exit-closes-the-pane), or close the pane in Herdr.

## Delete

Delete is available only for archived runs, workstreams and projects. **Review deletion** shows affected Drover record counts, shared artifacts retained and every recorded host checkout path left in place. Confirm by typing the current project/workstream slug or run name. The hub rechecks the preview, descendants and fresh native absence before one durable state change; changed records, live/reused panes and unknown hosts refuse deletion. Source files, Markdown claims, Git branches, PRs and panes stay unchanged. Ledger history remains, including the `doing`, `next` and `blocked` text of status reports; slug reservations and run-number counters prevent reuse. Deleted run capabilities reject delayed reports immediately, while exact-target remote token retirement reconciles through outages without sending pane input. Settings for missing scopes remain inert and hidden until a later settings save removes the orphan keys.
