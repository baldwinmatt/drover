# Conversation controls

A run’s **Conversation controls** section shows the verified native method before Exit is confirmed. Interrupt stops the current turn and keeps the conversation. Exit retains the run, questions, saved answers, artifacts, history and ticket claim; it never resolves or releases a source ticket. A fresh observation of agent absence confirms exit. Ordinary summaries, details and background observations record verified natural exits too; opening Conversation controls is unnecessary. Completed runs with unsettled controls or an exited, still-claimed source remain visible with active work until reconciled. A stopped dispatched run whose source remains claimed (or cannot be checked) stays visible for owner attention.

Every action has a durable request ID bound to its action, target, terminal, conversation, CLI and current native process/version evidence. The hub saves intent before input, checks the current pane and exact target again, and sends at most once. Repeating a request retrieves its outcome. A lost reply or interrupted hub leaves an uncertain attempt and disables further input; refresh and **Check outcome** only read and reconcile. They never resend.

If the original conversation is still live, the owner can inspect it and explicitly confirm **same conversation still running**. The hub freshly verifies the same native identity before saving that observation. Original delivery remains unconfirmed and the old request cannot be resent. An observed exit keeps saved answers waiting for an explicit supported resume. Archive also refuses unsettled control attempts. If an uncertain Interrupt is followed by verified absence of the same pinned native instance, that absence durably closes reconciliation and permits cleanup; the history still says delivery is unconfirmed, and the input is never resent. Unknown or replaced identity cannot supply this evidence. A last verified native-request marker survives agent disappearance. The owner can dismiss that exited request’s record, bound to the exit observation; this sends no approval or pane input. A fresh verified idle/done observation of the continuing conversation clears an already-resolved marker. Unknown or replaced identity cannot clear it. After a confirmed native exit, a fresh same-terminal shell observation permits archive without closing the shell pane.

Exit is disabled while the conversation is working, showing a native approval or missing identity. Use the pane to interrupt an unsupported CLI. An unavailable host, changed target, replacement pane/session, unverified CLI version or unresolved prior input cannot authorize control.

## Measured capability cells

Measured on macOS, December 3, 2026, with Herdr 0.9.5. A method measured on one version does not authorize a different running process. The hub requires native MCP `initialize.clientInfo` from this Drover bridge, authenticated by the local Unix peer and OS process ancestry. It binds the observed name/version to the pinned run, target, pane, terminal, native conversation, PID, process start identity, executable, and current foreground process group. Executable identity comes from the actual mapped image (macOS VM vnode metadata or Linux `/proc/PID/exe`), including file identity and mapping address; replacing the installed pathname or execing another image cannot borrow old metadata. The reporting bridge image must match the hub image. Hub PATH `--version` output and agent tool reports cannot supply this proof.

Only the measured macOS host cell is admissible. Linux and other operating systems stay disabled even when their process metadata is available and the native version matches. Only a launched local run with an inherited pane association and an unambiguous foreground CLI group leader plus its direct Drover bridge children can pass. Adopted, remote, missing-handshake, backgrounded, replaced, proxy-backed or otherwise unverifiable runs stay disabled. Extra foreground-group processes conservatively disable admission. Proof is ephemeral; a live bridge can re-register its metadata after a hub restart, but actions are never retried. Changed target/native identity or process start identity invalidates old proof. Delayed initialization from a still-living background CLI cannot authorize its replacement.

| CLI / exact version | Measured native method | Current admission |
| --- | --- | --- |
| Claude `2.1.336 (Claude Code)` | Idle/done `/exit`; working interrupt unverified under usage limit | Exit only with the current process proof described above |
| Codex `codex-cli 0.173.0` | Working Escape; idle/done `/exit` | Normal installed MCP sandbox omitted pane context: disabled without a verified run association |
| OpenCode `opencode v2.4.2` | Standalone idle/done `/exit`; working interrupt unverified | Observed MCP backend has no controlling TTY: disabled |
| Remote Claude | No current candidate remote method/process proof | Disabled; local evidence does not authorize remote input |

Native MCP metadata observed without model work prompts: Claude `claude-code` / `2.1.336`, Codex `codex-mcp-client` / `0.173.0`, OpenCode `opencode` / `2.4.2`. Unknown names/versions stay disabled.

The local checks used isolated named Herdr sessions and separately installed upstream CLIs. Codex was observed working with its native “esc to interrupt” indicator and idle after Escape. All three local `/exit` commands returned to the same shell without closing the pane. Claude’s resumed usage-limit menu was detected as blocked; it was not answered. That test tab was closed during cleanup, and no automatic continuation was left running. No claim is made that pasting `! sleep 30` through Herdr selects a token-free shell mode.

The opt-in native browser test launches an actual Claude run through Drover into an explicitly owned Herdr session with a workspace. It requires an already trusted checkout, sends no model work prompt, waits for native initialize and current process proof, clicks Exit in Chrome and checks pending-question retention. It never answers a trust or native approval. The demo alone forwards through a real-Herdr adapter adding Claude `--strict-mcp-config`, keeping unrelated configured MCP workers out of the owned test group. Default owner launches containing extra MCP workers remain conservatively disabled; production arguments/config are unchanged. Create the isolated session/workspace, then run:

```sh
DROVER_CONTROL_LIVE_SESSION=<owned-session> \
DROVER_CONTROL_LIVE_CWD=<already-trusted-checkout> \
DROVER_EVIDENCE_DIR=/tmp/drover-controls-evidence \
node tests/browser/run-controls-live.test.mjs
```

The normal `run-controls.test.mjs` uses controlled Herdr observations with the actual hub and Chrome, plus a clearly synthetic native client in an owned PTY connected through real Drover MCP bridges. It covers busy/approval refusal, delayed confirmation without a changed overview, immutable request IDs, changed panes, lost replies, restart, explicit reconciliation, retained questions and actual Markdown map-claim preservation. It also proves PATH/tool-text mismatch refusal, missing/adopted proof refusal, and delayed-old-handshake refusal after a same-terminal foreground replacement while the old process remains alive. Synthetic evidence is separate from the measured native matrix.

## Archived unverified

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

Verified native Exit stays available for live conversations. To remove the process itself, close the pane in Herdr.

## Owner prompts

An **owner prompt** is a follow-up instruction the owner sends to an existing local run. It is one record in a per-run delivery queue: frozen content, a request ID, the recipient run, an origin and a state. `owner` is the only origin created. The enum also reserves `agent`, `event` and `handoff`, which carry no owner authority, and the owner endpoint takes no origin and can never create them.

**States.** `queued`, `submitting`, `submitted` (sent to the terminal; receipt not confirmed), `delivered`, `failed`, `unknown`, `dropped`.

- `delivered` only with conversation evidence: the run's verified pane is seen `working` after the prompt was submitted. `working` is weak evidence (any later turn would also show it), which is why only one prompt is ever in flight. A `submitted` prompt whose turn is not observed within 60 seconds becomes `unknown`: it blocks the queue until the owner dismisses it, and it is never sent again. That also ends polling for the run. Drover never invents `delivered`, and does not promise arrival between turns: if the run went busy between the idle check and the send, the text may land in the agent's input buffer, which still counts as `submitted`.
- `failed` only when nothing was sent: the run was archived or its agent exited while the prompt waited, or Herdr refused the send before any input (`not_installed`, `line_limit`, `agent_pane_busy`).
- `unknown` when an attempt may have reached the terminal (a lost or errored reply). It is never retried. The owner can dismiss it (it stays `unknown` in history) or copy its text back to the draft.

**Queue.** Strict FIFO per run. At most 5 prompts may be `queued` for a run; a sixth is refused with a visible reason and the draft is kept. Each prompt is at most 8 KB. Only the head is attempted. A later prompt waits behind a head that is `submitting`, `submitted` (until `delivered`, or `unknown` after 60 seconds) or `unknown`, and for at least 4 seconds after a submission or delivery so a pane that has not yet shown its turn is not mistaken for idle. The owner can edit or drop a queued prompt; if the send claimed it first, the edit or drop is refused with "Already sending". A repeated request ID returns the existing record and never queues or sends a second copy.

**Edit.** A prompt can be edited only while `queued`. An edit replaces the text in place: the prompt keeps its position and its request ID, gains a revision and is shown as "edited". Earlier revisions are not kept, so a body stays in one place; the ledger hash follows the current text. The same text again changes nothing. The text obeys the same limits as a new prompt (8 KB, no control characters other than newline and tab, not empty). Edit and the send claim are decided under the same state lock, so exactly one wins: if the send claimed the prompt first, the edit is refused ("Already sending") and the sent text is unchanged; if the edit won, the send uses the edited text. After an edit the head is held for about 2 seconds before it can be claimed, so an owner who is still correcting it is not overtaken; the hold is not shown. Edit never resends: a `submitting`, `submitted`, `delivered`, `unknown`, `failed` or `dropped` prompt cannot be edited, and an `unknown` one is only dismissed or copied back to the draft.

**Text and argv.** The body is one exact argument to `herdr agent prompt <pane> <text>`. A leading `-` is safe: Herdr takes the second positional as the text (checked against Herdr 0.9.5 with an isolated, nonexistent session; a Herdr upgrade could change its parser, so recheck it then: `-hello`, `--wait`, `--help` all reach the server stage), whereas inserting `--` makes Herdr reject the text as an unknown option, so Drover does not add it. Control characters other than newline and tab (ESC, CR, DEL, C1 and NUL) are refused when the prompt is queued, so a body can never type escape sequences into the agent's terminal.

**Idle and identity.** A prompt is sent only when the pane is verified idle from Herdr's `agent_status` (`idle` or `done`). Anything unverifiable counts as busy, so the prompt waits. Immediately before sending, under the same input gate as trust, wake and control input, the hub reads a fresh snapshot and reverifies the host, Herdr target, terminal and conversation identity, then saves `submitting` before any input. A prompt stays `queued`, with its reason on the record, while a native approval, trust or control prompt is pending; text is never sent into one.

**Send control.** The send control is disabled, with its reason, when the run is archived, exited, not pinned and running, not local, has an unverified or mismatched target, is on a host in outage, has a native approval pending, or has uncertain input outstanding (an `unknown` prompt, an unsettled control, or an unacknowledged uncertain input). A busy run is not a reason: it queues. The browser keeps the draft per run (and across reloads); it is cleared only when a send is accepted, and survives refusals.

**Restart.** `queued` resumes. A prompt `submitting` at restart becomes `unknown`. `submitted` and `delivered` stay. Attempted input is never sent again.

**Attention.** An `unknown` prompt counts as the existing uncertain-input condition: it appears in the attention filter, disables conversation controls and blocks archive until the owner dismisses it. `queued`, `submitted` and `delivered` create no attention; `failed` and `dropped` show only on run detail.

**Privacy.** Bodies appear only in single-run detail and `owner-prompts` responses. Summaries, logs and the ledger never carry them. The ledger event `owner_prompt` records the request ID (as the reference), the actor (the origin, `owner`, for queueing, dropping and dismissing; `hub` for every other transition), each state transition with its time, and the SHA-256 of the content. Each record's hash is SHA-256 over a per-record random salt (kept in state, not in the ledger) and the content, so a short prompt such as "yes" cannot be confirmed by hashing guesses against the ledger. Records follow run deletion. At most 20 terminal records (delivered, failed, dropped, dismissed) are kept per run, the newest by arrival; `queued`, `submitting`, `submitted` and undismissed `unknown` records are never pruned.

**Interruption.** If the request that is sending a prompt is cancelled (the client disconnects), the record becomes `unknown` rather than staying `submitting`. If the outcome of a send cannot be saved, memory still records it and the next successful save persists it. A saved-answer wake never types into a pane holding an undismissed `unknown` owner prompt, or one that is `submitting`, `submitted`, or `delivered` less than 4 seconds ago.

**Observation and expiry.** The 60 second clock runs only on ticks that observed the pane: a verified matching instance of the recorded local conversation. Wake suppression (an unsettled control, an unknown prompt) does not stop observation, so a turn is still seen. If the pane cannot be observed (host outage, mismatched target), the clock waits, but never for more than 10 minutes: a prompt `submitted` that long ago becomes `unknown` whether or not the pane could be observed. If the recorded pane is gone, holds a different terminal or session, or is reported under another pane ID, the prompt becomes `unknown` at once. Dismissing an already dismissed prompt returns the existing record. If the run exits or is archived while a prompt is `submitted`, the prompt becomes `unknown` at once, never `delivered` and never `failed`, so it cannot be resent.

**Short turns (known limitation).** Herdr's snapshot offers only `agent_status`; it has no turn counter or output marker. Delivery evidence is therefore a sample of `working` taken about every 2 seconds, and a turn that starts and ends between two samples is never seen. That prompt becomes `unknown` after 60 seconds although it ran, and holds the queue until dismissed. Drover prefers this false `unknown` to ever sending the same text twice. After checking the pane, the owner can Dismiss it and send again. `line_limit` and `agent_pane_busy` are failure kinds `agent prompt` does not currently produce; the handling is harmless and its detail is fixed text, never Herdr's message (which could echo the prompt).

**Request IDs.** A terminal record that was pruned (see Privacy) no longer deduplicates its request ID, so a very late retry of an old ID would queue again. The browser mints a new ID after every definitive result, so this does not arise in normal use.

## Herdr workspaces

Local launches (direct, workflow, map and linked fresh run) go into a Herdr workspace that Drover owns for the run's workstream. The binding key is `(project ID, workstream ID, host, exact Herdr target)`, never a display name, so same-named workstreams in different projects and different Herdr targets get separate workspaces. The binding is a workspace ID plus a Drover token, stored in the hub state and written at the end of the workspace label as `[drover:<token>]`. Renames are not pushed: the label is set at creation.

- **Create.** Under a hub lock, after journalling a request ID and token in the hub state. Any journal entry still present is unresolved, whether the hub was killed, the reply was lost or Herdr returned an error: Drover lists the workspaces and matches the token first, and does not create again. An unmatched entry blocks a new create for 30 seconds from its start, and its token is never replaced before then. Only Herdr's own parameter refusal (or Herdr not being runnable) proves nothing was created and clears the entry; every other error leaves it unresolved. If the journal cannot be saved, the launch fails with a named reason and nothing is sent to Herdr.
- **Verify before every launch.** The bound workspace must exist and its label must carry the token. The marker must be the last token of the label. Present with a missing or different marker (relabelled, or Herdr reused the ID for another workspace): the launch is refused with a named reason, the workspace is never adopted, and no other workspace is used. There is no automatic release. To recover by hand, either edit the workspace's label in Herdr so it ends with the marker named in the refusal, or close that workspace in Herdr (an absent ID is recreated on the next launch).
- **Deleted workspace.** If the ID is absent, the next launch recreates the workspace with a new token, rebinds it and records a `workspace_recreated` ledger event. Existing runs stay pinned to their panes; nothing is moved.
- **Never closed.** Drover never closes a workspace it owns and leaves the root tab that `workspace create` adds alone. Deleting a project or workstream removes its bindings and create journal in the same commit, but closes nothing: the workspace stays in Herdr, unowned, until the owner closes it.
- **Capability probe.** Herdr 0.9.5 or newer is required, tested by a probe (`workspace create --help` offers `--cwd`, `--label` and `--no-focus`, and the snapshot is a Herdr snapshot; an omitted workspace list means an empty session), not by parsing the version. A failed probe refuses the launch with the named reason. Herdr Core stays disabled, and an unreachable server refuses the launch with Herdr's error.
- **Grouping skipped, with a reason shown in the run detail:** a run with no workstream, and any remote host (workspace operations arrive with the spoke protocol bump). They keep the session's first workspace.

Not part of this release: remote runs, agent messaging, wakes, handoffs, discovery and watchers.
