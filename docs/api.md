# Rank API

Projects and workstreams list by priority, then rank (see the glossary). Rank is the stored position in the state file's `projects` and `workstreams` arrays, so it adds no persisted field and older state files load in their existing order. `GET /api/overview` returns both lists in this order. The attention queue ignores rank.

## Move

- `POST /api/projects/:id/move`
- `POST /api/workstreams/:id/move`

Body: `{"direction": "up"}` or `{"direction": "down"}`. Any other value is a 422.

The item swaps with its nearest neighbour in the same bucket: for a project, every unarchived project with the same priority; for a workstream, every unarchived workstream of the same project with the same priority. Neighbours in other buckets and archived items are skipped, and they do not occupy rank positions.

- Success returns the same shape as the priority endpoints: `{"ok": true, "project": ...}` or `{"ok": true, "workstream": ...}`.
- Moving past the bucket edge, or moving an archived item, succeeds and changes nothing.
- An unknown ID is a 400 with an error message, as for the priority endpoints.
- The new order is saved before the call returns. If the save fails, the order in memory is restored and the call fails.
- Owner authentication applies, as for the other owner actions.

# Outcomes API

`GET /api/outcomes?since=<ms>` answers "what did my agents do" from the ledger alone. It is read-only and needs the owner login, like the other read routes (an unauthenticated request is refused). It reads the ledger through the same reader as `/api/ledger`, so entries the owner hid with a tombstone are not counted. It never reads state, and the ledger holds no question or answer text, so none can appear.

`since` is a Unix timestamp in milliseconds. Left out, it is the past seven days. Anything else (empty, negative, decimal, `7d`, more than 16 digits) and a `since` given more than once is a 400 with `{"ok": false, "error": "since must be a Unix timestamp in milliseconds"}`.

The reply is `{"ok": true, "outcomes": {...}}`. `outcomes` holds:

- `status`: the history reader's marker. `ready`; `missing` when there is no ledger file (nothing is listed); `incomplete` when some ledger records could not be read, or a run event the summary needs (launch, adoption, outcome, exit, question, artifact, push or move) inside the window has no project or workstream ID, so that run cannot be placed. The readable ones are still summarised, and `message` says which of the two happened. Other events that carry a run ID but no workstream, such as a deletion record, are not used and do not change the status.
- `since_ms`, `until_ms`: the window, fixed once per request (`until_ms` is when the request arrived; events after it are ignored). A run is listed when the ledger has at least one event of it in the window. A `since` after `until_ms` is not an error: the list is empty, `status` is `ready`, `since_ms` equals `until_ms` and `message` says `since` is in the future.
- `truncated`: `true` when anything below was left out to keep the reply bounded.
- `workstreams`: one entry per workstream with `project_id`, `project_name`, `workstream_id`, `workstream_name`, `link` (`#ws:<id>`), its `runs` and `runs_cut`. At most 200 runs are listed per workstream; the newest are kept and `runs_cut` counts the older ones left out.
- Each run has `run_id`, `link` (`#run:<id>`), `run_name`, `launched_ms`, `finished`, `finished_ms`, `duration_ms`, `owner_needed`, `artifacts`, `artifacts_cut`, `pushes` and `pushes_cut`. At most 50 artifacts and 50 pushes are listed per run; the `_cut` fields count the rest.

What each measure means, and when it is `"unknown"` (never a guess):

- `finished` is `exited` when the ledger recorded the agent exiting, `failed` when it recorded the run failing, otherwise `unknown`. A failure is not undone by a later exit; a later `running` outcome clears both. A run with no such record may still be running, so it is not reported as unfinished. `finished_ms` is that event's time or `"unknown"`.
- `launched_ms` is the launch or adoption event, or `"unknown"` when the ledger has none (for example the run came from before the ledger).
- `duration_ms` is exit time minus launch time, only for an `exited` run with both known; otherwise `"unknown"`.
- `owner_needed` counts the questions the agent asked in the window. Approvals and other owner prompts are not counted.
- A run is listed under the workstream of its latest placement in the ledger: a `run_moved` event moves it.
- `artifacts` lists each artifact the run reported in the window (`artifact_id` and `reference`). `pushes` lists each push the run reported (`reference` and `sha`), each push once. The ledger text is agent-supplied, so a `reference` is passed through only as an `http` or `https` URL of at most 512 bytes with no whitespace or control character, and a `sha` only as 7 to 64 hexadecimal characters. Anything else is `"unknown"`, not cleaned up or cut.
- Names are the labels the ledger recorded, capped at 120 characters with control characters removed, or `"unknown"`.

## Review counts for a map

`GET /api/maps/:id/gates` is read-only and reads the ledger as `/api/outcomes` does. The reply is `{"ok": true, "gates": {"status", "message", "tickets": [{"ticket", "reviews", "issues_found", "passes", "latest", "incomplete"}]}}`; how they are counted is in [history](history.md).

## Project creation and checkout folders

- `POST /api/projects` takes `name` and optionally `slug`, `priority` (default `next`), `default_host` and `checkouts` (host ID to absolute path). They are saved together: a refused value creates nothing.
- `GET /api/hosts/:id/directory?path=` returns `{"ok": true, "exists": bool}`: whether `path` is a folder on that host.
- `POST /api/hosts/:id/directory` with `path` and optional `git_init` creates the folder and any missing parents, then runs `git init` if asked. An existing folder is accepted.
