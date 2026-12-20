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

`since` is a Unix timestamp in milliseconds. Left out, it is the past seven days. Anything else (empty, negative, decimal, `7d`, more than 16 digits) is a 400 with `{"ok": false, "error": "since must be a Unix timestamp in milliseconds"}`.

The reply is `{"ok": true, "outcomes": {...}}`. `outcomes` holds:

- `status`: the history reader's marker. `ready`; `missing` when there is no ledger file (nothing is listed); `incomplete` when some ledger records could not be read (the readable ones are still summarised, and `message` says so).
- `since_ms`, `until_ms`: the window. A run is listed when the ledger has at least one event of it in the window.
- `workstreams`: one entry per workstream with `project_id`, `project_name`, `workstream_id`, `workstream_name`, `link` (`#ws:<id>`) and its `runs`.
- Each run has `run_id`, `link` (`#run:<id>`), `run_name`, `launched_ms`, `finished`, `finished_ms`, `duration_ms`, `owner_needed`, `artifacts` and `pushes`.

What each measure means, and when it is `"unknown"` (never a guess):

- `finished` is `exited` when the ledger recorded the agent exiting, `failed` when it recorded the run failing, otherwise `unknown`. A run with no such record may still be running, so it is not reported as unfinished. `finished_ms` is that event's time or `"unknown"`.
- `launched_ms` is the launch or adoption event, or `"unknown"` when the ledger has none (for example the run came from before the ledger).
- `duration_ms` is exit time minus launch time, only for an `exited` run with both known; otherwise `"unknown"`.
- `owner_needed` counts the questions the agent asked in the window. Approvals and other owner prompts are not counted.
- `artifacts` lists each artifact the run reported in the window (`artifact_id`, and `reference`, the ledger's safe reference with query and fragment removed, or `"unknown"`). `pushes` lists each push the run reported (`reference`, `sha`, each or `"unknown"`).
- Names are the labels the ledger recorded, capped at 120 characters with control characters removed, or `"unknown"`.
