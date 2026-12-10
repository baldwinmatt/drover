# Deleting history writes a tombstone and never rewrites the ledger

Decided with the owner on 2026-12-09 (XDG map, ticket 09). Follows [ADR 0007](0007-state-json-is-disposable.md).

## Decision

- **Tombstones live in the ledger.** Deleting a workstream or run appends a `deleted` record to `ledger.jsonl`. Readers, the history index and `recover --ledger` filter on it. `ledger_deleted` leaves `state.json`, so a state loss cannot bring deleted history back.
- **Delete hides; it does not erase.** The ledger is strictly append-only and is never rewritten. `ledger::purge`, `ledger_pending_purges`, `ledger_purge_error` and the "physical purge pending" message are removed. Deleted prompt and question text stays on disk in the ledger.
- **`recover --ledger` honours tombstones.** Hidden entries stay out of the outline.
- **Backup is a documented path, not a hook.** Back up `~/.config/drover/` and `~/.local/share/drover/`; `~/.local/state/drover/` is optional. `ledger_backup` stays out of scope.

## Consequences

- The glossary and `docs/recovery-and-release.md` must say delete hides history and does not erase it. Any wording that promises removal changes.
- The history index handles a new record type; existing legacy `ledger_deleted` ids migrate into tombstones during the doctor migration ([ADR 0008](0008-doctor-migrates-the-legacy-layout.md)).
- Erasing text from disk is not offered; adding it later is a new feature.
