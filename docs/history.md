# Workstream history

Each workstream shows its recorded history, newest first, with links to runs and artifacts. Older and newer pages keep the complete history reachable. Agent status, artifact and push reports are grouped into one count per UTC day; open the count to reach every report and its links. Older pages and report details keep the snapshot you opened while new events arrive; reload the latest history to see those new events. Deletions, truncation or ledger replacement invalidate the snapshot and require a reload. A report that set `doing`, `next` or `blocked` (see [run API](run-api.md)) shows them in the day's report list. History reads only `ledger.jsonl`, which holds no question, answer or status message text. A missing, incomplete or unreadable ledger is shown explicitly without disabling current workstream controls.

## Read index

The history reader builds a disposable, private temporary read index with bundled SQLite through `rusqlite` (default features disabled). The ledger and state file remain authoritative. At most four snapshots are retained, each with a 2 MiB pager cache; unchanged files reuse their index after two bounded content-verification reads of the captured prefix; metadata alone never proves unchanged bytes. Scanning and paging run outside the async runtime, and each response is bounded to 100 entries and 256 KiB. The temporary index retains only validated IDs, timestamps, bounded display labels and validated status parts, and is deleted when closed.

## GitHub watch health

Transient GitHub watch health (rate limited, no credential, transport, timeout and the recovery to `ok`) is not written to the ledger, so a flapping watch adds no history entries. It goes to the [hub log](diagnostics.md#hub-log). Ledger entries of kind `github_watch_health` written by earlier versions are still read and listed by `/api/ledger`. They belong to the project, not a workstream, so no workstream history showed them before and none does now.

## Outcomes across runs

`GET /api/outcomes` summarises the same ledger across projects and workstreams for a time window (finished, duration, questions asked, artifacts and pushes), with the same `ready`, `missing` and `incomplete` markers as history and the same tombstone rule: an entry you deleted is not counted. See the [Outcomes API](api.md#outcomes-api). The **Outcomes** row in the rail (under **All agent runs**) shows it as a page: runs grouped by workstream with their finish, duration, questions asked, artifacts and pushes, for the past 24 hours, 7 days (the default) or 30 days. The page reads the ledger when opened or on **Refresh**, not on every poll. There is no command for it yet.

## Ticket gates

A map-ticket run can report where its ticket stands in the review loop (review, fix, pass, pass with minors, blocked, with the round and the issues found). Each change writes one `ticket_gate` ledger event with those counts and no text; see [run API](run-api.md).

The map page totals those events per ticket: reviews, issues found, passes and the latest gate. A review is one round of one run, and a round's issues are the most it reported. A ticket is marked incomplete when a run skipped a round, and every ticket is when the ledger cannot be read in full.
