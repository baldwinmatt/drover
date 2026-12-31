# Run summaries and details (version 1)

Run retention is unchanged. Every durable run remains available; pagination changes transfer and browsing, not deletion, archive state, or history. Full `Run` records, frozen launch instructions, source previews and ledger semantics remain unchanged in durable state.

## Owner API

The authenticated loopback HTTP API and local hub socket expose explicit version 1 operations:

Socket connection semantics (half-close, cancellation) are documented in [Hub socket connections](recovery-and-release.md#hub-socket-connections).

| HTTP | Hub request `op` | Result |
| --- | --- | --- |
| `GET /api/run-summaries/v1` | `run_summaries_v1` | `{ok, version:1, runs, total, next_cursor}` |
| `GET /api/runs/:id/summary/v1` | `run_summary_v1`, with `run_id` | `{ok, version:1, run}` |
| `GET /api/runs/:id/detail/v1` | `run_detail_v1`, with `run_id` | `{ok, run}` containing the complete `RunView` |
| `GET /api/run-archive/candidates` | `archivable_runs_v1`, with optional `search` | `{ok, run_ids}`: every unarchived run matching the search |
| `POST /api/run-archive/preview` | `preview_archive_runs`, with `run_ids` | `{ok, runs}`: each run's `warnings`, or the `problem` that stops it; changes nothing |
| `POST /api/run-archive` | `archive_runs`, with `runs: [{run_id, acknowledged}]` | `{ok, results}`: each run `archived`, `changed` (with its current `warnings`) or `failed` (with `error`) |

The two `POST` operations take at most 200 runs. `archive_runs` archives a run only if the keys of its current warnings are exactly `acknowledged`; `ArchiveRun` for one run also accepts keys of warnings that have since gone.

Summary pages accept `limit` (default 50, range 1–200), optional `cursor`, and optional `workstream_id`, `host`, `map_id`, `search`, `attention` and `unarchived` filters, and `sort` (`name`, `project`, `workstream`, `state`, `report` or `cli`) with `descending`. Socket requests put these fields alongside `op`. Search matches readable run names/IDs and project/workstream friendly names and slugs, case-insensitively. Omit optional filters or use the exact same filters on continuation requests.

`RunSummary` (struct `RunSummary` in `src/run_list.rs` is the authoritative field list) contains run identity, readable naming, list/status text, host/pane/conversation identifiers, source navigation metadata, report/attention timestamps, uncertainty evidence, trust-decision metadata (`trust_decision`, `trust_request_id`, `native_blocked`), launch-input evidence (`launch_prompt_outcome`, `delivery_acknowledgements`), source tracking (`source`, `source_request_id`, `source_stage`, `workflow_request_id`), lifecycle (`completed_ms`, `archived_ms`, `proven_never_started`), `waits` (what the run is waiting on, omitted when empty), `claim_release_pending` (a failed map run whose ticket claim is not yet released or abandoned) and fresh verification/control availability. It excludes `launch` and `source_preview`, including all duplicated instructions, task prompts and final prompts. Obtain those only from the single-run detail operation. Summary projection and live verification are restricted to the requested page; source membership/order validation reads compact metadata rather than cloning or serializing every full run.

Without `sort`, pages order by creation time descending, breaking ties by permanent run ID descending; with it, that order breaks ties, and runs with no value (a run that never reported) come last. A cursor is refused once the order of the matching runs changes, so a sorted traversal restarts when, for example, a new report arrives. A cursor fixes the durable run prefix observed on the first page. Runs appended later appear in a new traversal, without displacing records in an existing traversal. Names, status, reports and verification can update while the same run identities retain their page positions. A rename that changes which records match a search invalidates that cursor; start a fresh traversal. The cursor validates its version, source prefix, ordering metadata and filters. It also works after hub restart when that prefix is preserved. Invalid or replaced-source cursors are refused; restart from the first page rather than silently appending incompatible results. Cursors are opaque, bounded strings, not owner-editable offsets.

`total` counts the runs in the fixed prefix that match the filters. With `attention=true`, only currently actionable/attention-associated runs match. A run matches when it has any of: an open question (waiting or saved answer); a completion that needs attention (a failed or unverified completion); a blocker reported mid-run; a stored attention age (`attention_since_ms`); an `awaiting_owner` state; a pending native request, including one recorded before the agent exited and not yet dismissed; an unsettled conversation control; an exited map-dispatched run whose source ticket claim still needs review; an unacknowledged or uncertain agent input; or an affected host outage (the local session's, or a remote host whose link is not connected). `total` then counts those matching runs, and `next_cursor` is null once no further matching run exists, so an empty page followed by a continuation cursor does not occur. Attention conditions remain live and a fresh traversal picks up newly actionable runs. Priority admission and attention age follow the existing queue rules. The attention filter uses the stored observations before verifying the returned runs. Verification can update and persist a run's `attention_since_ms`, as can the host monitor. Acknowledging attention, answering questions, and changing priority use dedicated owner actions.

## Command line

`drover queue` prints Needs you in the browser's order; `drover runs` prints every run with status, verification, host, workstream and age (`--all` adds archived ones). Both talk to a running hub over its socket, so neither needs a browser login or a port; pass `--state-dir` or `--socket` for a hub that is not the default. Run them on the hub machine, for example over SSH. With no hub they fail and say so; `drover recover` reads a ledger without one.

`drover work` prints the branches and pull requests live runs have claimed or reported; see [coordination](coordination.md).

**Trust boundary.** The socket is mode 0600: only the hub's user (and root) can connect. The socket also accepts every owner write, so these commands being read-only limits what they do, not what that user can do. They send the reads the browser polls with, so the hub records the same host observations it would for an open tab.

`--json` prints one document with `version: 1`. Fields may be added within a version; a removed or renamed field, or a changed meaning, raises it. Question and answer text, recommendations, notes, agent report text, provider error text and tokens are never printed. Names, map and artifact titles, repository names and checkout-relative map paths are.

- Queue: `{version, items, warnings}`. Each item has `id`, `kind`, `priority` (null for a host warning), `since_ms`, `project`, `workstream`, `run_id`, `run`, `question_id`, `host`, `subject`, `verification` and `stale`.
- Work: `{version, items, warnings}`. Each item has `targets` (`{kind: "branch", repository, branch}` or `{kind: "pull_request", repository, number}`) and `runs`, each with `id`, `name`, `project`, `workstream`, `host`, `status` and `evidence` (`{kind, ms}`; kind is `claimed`, `pushed` or `reported_pull_request`).
- Runs: `{version, runs, warnings}`. Each run has `id`, `name`, `cli`, `status`, `host`, `project`, `workstream`, `created_ms`, `verification`, `stale`, `archived` (the run or its workstream or project) and `archive_warnings` (the warning codes the owner overrode to archive it; a process may still be running).

The queue rules are a second copy of the browser's (`src/ui/script-state.js` and `src/cli_read.rs`); change both, and extend `tests/fixtures/needs-you.json`.

## Browser behavior

The page polls `GET /api/snapshot`, one reply holding what the single read endpoints return, so a part can fail by itself. It takes the run list's `workstream_id`, `host`, `map_id` and `search` filters, `run_limit` and `search_limit`, `sort`, `descending` and `unarchived` (which add `runs.sorted`, the All agent runs page in that order across all runs), and `linked`, a comma-separated list of run IDs to summarize even when no page holds them (`runs.linked`; an unknown ID is left out). An `If-None-Match` carrying the last `ETag` gets `304` with no body while nothing but observation times has changed; the `x-drover-volatile` header then lists their current values in the order of the last full reply's `volatile` JSON pointers. The single endpoints remain.

Polling reads compact pages for the current view plus an independent attention traversal. Workstream/host/map views query their own history, so old work is accessible without paging unrelated runs. The rail shows loaded/total counts and an explicit Load older runs action. The existing filter queries all retained names, independently of the current history page. Older actionable runs remain eligible for Needs you without loading historical pages first.

Opening a run immediately displays its compact status, uncertainty and verified controls while obtaining saved launch/source details on demand. An eight-entry in-memory detail cache retains frozen launch/source settings; subsequent polling overlays fresh summary/verification data and does not refetch full prompts. An opened older run receives a cheap single-run summary even outside loaded pages. Visible history and artifact references also resolve missing run labels through cheap single-run summaries; their links remain clickable without loading prompts or unrelated history. Owner actions still go through the existing handlers and fresh backend identity checks. Explicit action responses can update cached details. Details failures have a visible retry. Run records, question delivery, source confirmation, adoption/reconciliation and history retention are unchanged.

## Migration and compatibility

The old unpaginated `Request::Runs` and `GET /api/runs` operations are retired, rather than silently returning a different shape. No unpaginated full-list compatibility path remains: the UI, doctor's run-scoped probe, process tests, browser tests and local/mixed acceptance harnesses have migrated. An old HTTP list request is unsupported; use the versioned routes. Tests and consumers needing launch contents request the specific run's details explicitly. No persisted run records are removed or rewritten by this API migration.

The MCP bridge has no owner run-list tool/caller. Doctor uses `Overview` for socket connectivity and `RunSummaryV1` for its selected run, avoiding a full-list or full-prompt probe. Spoke protocol **6** (5 added the Herdr target to Hello and 6 added the workspace operations; the hub accepts spokes on 5 through 6 and refuses any other protocol at the handshake) keeps its version handshake and request/reply envelopes, but its remote contracts are additive within protocol 5 (protocol 6 carries them unchanged), not unchanged: `RemotePayload::QuestionBatch`; `completion_outcome` on `RemotePayload::Status`; `batch_id`, `note` and `shared_note` on `RemoteAnswer`; `ask_question_batch` and `get_question_batch` in the spoke agent allowlist; the MCP tool catalog gains `drover_ask_question_batch` and `drover_get_question_batch`; the `PrepareRun` registration equality check also compares `source_request_id` and `source_preview`; `SourceOperation::InspectDecision` is a new source request; and the `ReadMap` reply adds the ticket fields `has_answer`, `review_before_close` and `content_hash` and a `decision` field. The handshake compares the protocol range (the hub accepts 5 through 6), not the build, so a spoke or hub built before these additions that also reports protocol 5 cannot handle them and the handshake does not detect it. No new summary/detail operation is forwarded to or substituted for a spoke operation. Hub owner API versioning is explicit in the new operation/route names; remote compatibility continues through the existing protocol.

Lifecycle metadata (`completed_ms` and `archived_ms`) remains in every summary. The UI retains its explicit Finished/Archived disclosures and restore controls; paging never archives or removes a record. The lifecycle browser harness uses summaries for status and explicit details for full saved source identity.

Pinned `herdr_target` metadata remains in summaries, so doctor and run diagnostics stay exact without loading saved prompts. The browser's Herdr-target and artifact callers use the versioned summaries API.

Runs cannot be moved between workstreams in 0.1.0 or 0.1.1: no request, route or control reassigns a run's workstream. (History still displays any existing `run_moved` ledger record, but nothing emits one.)

## Owner question dismissal

`POST /api/questions/{id}/dismiss` requires an authenticated owner session and a fresh Herdr snapshot showing the recorded terminal is absent. Verification reports this as `terminal_absent`; an exited conversation can have status `gone` while its terminal still holds a shell. The operation closes a waiting or saved-answer question as `dismissed`, retains its text and any saved answer, and records an owner-attributed `question_dismissed` ledger event. A dismissed question leaves the attention queue and no longer blocks archive. The run-scoped MCP tools remain agent-facing. A local agent retrieving a dismissed question receives its dismissal status. A spoke may already hold a copy of an answer sent before dismissal.

`POST /api/question-batches/{id}/dismiss` closes every open question of one question batch under the same proof: an authenticated owner session and a fresh Herdr snapshot showing the recorded terminal is absent (`terminal_absent`). All open questions in the batch become `dismissed` in one atomic save, so a failed save leaves every question as it was. Question text and saved answers are retained, the batch version advances so an unsent reviewed draft must be reviewed again, and each closed question records an owner-attributed `question_dismissed` ledger event. Repeating the request after the batch is closed returns its recorded state and records nothing. The browser offers a confirmed Dismiss batch control only while the run's absence is verified.

## Owner prompts

Owner prompts go to one existing run, local or remote (the hub sends to a remote run through the spoke, see [spoke](spoke.md)), through a durable per-run queue; see [Owner prompts](run-controls.md#owner-prompts) for the states and rules.

| HTTP | Hub request `op` | Result |
| --- | --- | --- |
| `GET /api/runs/:id/owner-prompts` | `owner_prompts`, with `run_id` | `{ok, owner_prompts, send}` |
| `POST /api/runs/:id/owner-prompts` body `{request_id, content}` | `queue_owner_prompt`, with `run_id`, `request_id`, `content` | `{ok, owner_prompts, send}` |
| `POST /api/runs/:id/owner-prompts/:request_id/edit` body `{content}` | `edit_owner_prompt`, with `run_id`, `request_id`, `content` | `{ok, owner_prompts, send}` |
| `POST /api/runs/:id/owner-prompts/:request_id/drop` | `drop_owner_prompt`, with `run_id`, `request_id` | `{ok, owner_prompts, send}` |

`owner_prompts` lists the run's records in queue order: `request_id`, `run_id`, `origin`, `state`, `content`, `content_hash` (salted per record), `salt`, `created_ms`, `updated_ms`, `detail`, `revision` (the number of edits; 0 means as first queued), `edited_ms` (present only after an edit) and, for a dismissed unknown prompt, `dismissed_ms`. `send` is `{enabled, method, reason}`: when `enabled` is false, `reason` says why. A refused queue request returns the reason as the error and creates nothing. The request has no origin field; the origin is always `owner`. The queue and edit bodies reject unknown fields (`deny_unknown_fields`). `edit` replaces the text of a `queued` prompt only; any other state is refused with a reason (see [Edit](run-controls.md#owner-prompts)). `drop` drops a `queued` prompt or dismisses an `unknown` one; its request body must be the JSON object `{}` (any field is rejected).

`GET /api/runs/:id/detail/v1` (`RunView`) additionally carries `owner_prompts` (omitted when empty) and `send_control` (the same `{enabled, method, reason}`). Only this detail response and the owner-prompts responses carry bodies. `RunSummary` and the plain `RunView` returned elsewhere do not, and `attention=true` matches a run with an undismissed `unknown` owner prompt.

## Status message convention

`drover_report_status` takes free text in `message` (at most 4000 characters) and, optionally, the structured fields `doing`, `next` and `blocked` (at most 1000 characters each). The hub does not parse `message`. A `next` or `blocked` of `no` or `none` counts as absent. Each report replaces all three fields, so a report without `blocked` clears an earlier blocker. They are returned as `status_parts` on `RunView` and `RunSummary`, and a spoke run's arrive with its status event. Each report's fields are also kept in the ledger and shown in [workstream history](history.md).

A `blocked` field on a report that does not finish the run raises an **Agent blocked** item in **Needs you** until a later report leaves it out, the run finishes or exits, or it is archived. It is not raised when the run has asked a still-waiting question since first reporting that blocker, because the question is already in the queue. `status_parts.blocked_since_ms` is when the blocker was first reported; repeating the same text keeps it, so an acknowledged item stays acknowledged. `completion_outcome: "blocked"` is different: it means finished but blocked.

The `report-status` agent skill (`.agents/skills/report-status/SKILL.md`, linked from `.claude/skills/`) asks agents to send them, and the same parts as one `doing: ... | next: ... | blocked: ...` line in `message`, at the start, at milestones, when blocked and at completion, and to pair a blocked report with `drover_ask_question` when the owner can unblock the run. Claude Code is the CLI whose skill path it uses; whether Codex or OpenCode load it, and whether it is present in remote checkouts, is not verified.

`drover_report_status` also takes an optional `ticket_gate` object, only for a run launched from a map ticket: `{"gate": "review" | "fix" | "pass" | "pass_with_minors" | "blocked", "round": 1-99, "issues_found": 0-9999}`. `round` is the review round, counted from 1; a `fix` report carries the round of the review it fixes, and `issues_found` is that round's total. It is additive and sends no new spoke request. A gate that is not valid, or from a run that is not a map-ticket run, refuses the whole report with one fixed message and writes nothing. The ledger gets one `ticket_gate` event per change of the reported gate (map, ticket, gate, round and issue count; no text), so a repeated identical report adds none. A spoke run's gate arrives with its status event; the hub keeps the status and drops a gate when the run is not a map-ticket run.

