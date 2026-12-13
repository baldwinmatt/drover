# Archive, restore and delete

Archive and Archive unverified change Drover's records only: they never exit an agent, close a pane or resolve a ticket, and they preserve artifacts and history. To stop a run's process, use [Exit](run-controls.md#exit-closes-the-pane).

## Archive a run

Archive is an explicit owner action. Finished runs can be cleared with **Archive** once their pane is gone and all questions and approvals are settled.

- A live pane or unknown host/run state blocks archive, even after completion.
- A gone run that has not reported completion offers **Archive anyway**, with an explanation.
- A failed launch can be archived directly when Drover recorded that it stopped before requesting a Herdr launch. Other archive actions require verified terminal absence.
- **Exit** archives the run itself after a verified exit, unless a blocker applies (see [Exit closes the pane](run-controls.md#exit-closes-the-pane)). Such a run sits in Finished with the reason shown.
- A never-started map run whose dispatch claim is not yet released retries the release first. A transient error blocks archive until the release is confirmed. A permanent one needs **Archive anyway**, which abandons the claim and leaves the ticket claimed in its map until you free it there (see [maps and documents](maps-and-documents.md#dispatch)).

Finished runs appear in a collapsed counted group. Archived runs are hidden behind **Archived (n)** with **Restore**. Group preferences persist in this browser. Enable **Include archived** to find archived run names in the rail.

### For agents

Report completion with `drover_report_status({"message":"Finished the task","completed":true})`. Ordinary progress reports clear that completion marker. For the `completion_outcome` argument that auto-close needs, see [auto-close](auto-close.md).

## Archive a workstream or project

Archive and restore are available on workstreams and projects. Archive checks every descendant against fresh host state and refuses live or unknown panes, pending questions, saved undelivered answers and unresolved input. The confirmation explicitly covers absent runs that have not reported completion.

- A project archive cascades atomically. Restore restores only children archived by that action, preserving earlier individual archives. Restore a parent before its children.
- Archived work stays out of the default rail, filter and attention queue, and cannot launch, adopt or dispatch new runs.
- Enable **Include archived** to find it. History, claims and source files stay intact.

## Archive unverified

Archive normally needs proof that the run's recorded terminal is gone. When Drover cannot get that proof, the owner can still clean up with **Archive unverified**. It applies to a run (or the stale runs in a workstream or project) whose process cannot be verified because:

- the recorded Herdr session is not the host's current target (for example a run recorded on `drover-demo` after the hub moved to `default`),
- the recorded session is the current target but Herdr reports `server_not_running`, or
- the remote host's spoke is gone, rebound or disconnected.

It never applies when a live matching pane is seen, and it never covers open questions, pending approvals or uncertain input.

What it does:

- Changes Drover's records only. It sends no input to and closes no pane, in the recorded or the current session.
- Evidence is read-only: one `herdr --session <recorded> api snapshot`. A remote run with a gone spoke is shown as "not checked: spoke unreachable" and makes no remote call.
- The run page and the project and workstream pages list the blocking run, the reason, the evidence and the available actions before any click. The acknowledgement modal warns that a process may still be running; a persistent "Archived unverified" banner stays on the archived run and on any archived containing workstream or project.
- Ticket claims are kept and listed; map Markdown is not edited.
- Restore returns the run to its unverified state: the blocker and the banner come back, and the run is archived unverified again rather than normally.
- The ledger event `run_archived_unverified` stores the recorded session, the current target and the probe result, never pane contents or prompts.
- Permanent deletion still requires archive first. The deletion preview lists runs archived unverified (their processes are not stopped by deleting records) and held ticket claims.

To stop the process, use [**Exit**](run-controls.md#exit-closes-the-pane), or close the pane in Herdr.

## Delete

Delete is available only for archived runs, workstreams and projects. **Review deletion** shows affected Drover record counts, shared artifacts retained and every recorded host checkout path left in place. Confirm by typing the current project/workstream slug or run name. The hub rechecks the preview, descendants and fresh native absence before one durable state change; changed records, live/reused panes and unknown hosts refuse deletion. Source files, Markdown claims, Git branches, PRs and panes stay unchanged. Sanitized ledger history remains; slug reservations and run-number counters prevent reuse. Deleted run capabilities reject delayed reports immediately, while exact-target remote token retirement reconciles through outages without sending pane input. Settings for missing scopes remain inert and hidden until a later settings save removes the orphan keys.
