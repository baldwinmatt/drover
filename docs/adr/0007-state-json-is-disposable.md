# state.json is disposable; the ledger and registry are the durable record

Under the three-tier layout ([XDG map](../../.scratch/xdg-layout/map.md)), `state.json` is machine state. It can be deleted and Drover starts again. This ADR records what that costs and what "durable" now means. Decided with the owner on 2026-12-09 (ticket 04).

## Decision

- **Durable means ledger or registry.** The ledger keeps run history: id, workstream, kind and status changes. The registry keeps projects, workstreams, workflows, slugs, `default_host` and `checkouts`. Both survive loss of `state.json`.
- **Agent run.** Its history is durable. Its live identity (native session, pane, terminal, working directory, launch spec, host, spoke) is machine state and may be lost.
- **Only registry data moves.** Slugs, `default_host` and `checkouts` move to the registry, as already planned. Nothing else moves, and the ledger schema does not change. Question and answer text stays out of the ledger, so its privacy stripping is unchanged.
- **After a loss, the rest is gone.** Open questions, receipts and map claims vanish. Runs show as history only. A map ticket whose claim was lost can be claimed again. `drover doctor` reports what was lost; it does not guess or ask the owner to confirm each run.
- **No restore gate.** The hub starts normally without `state.json`. It does not refuse to start or ask the owner to choose between backup and fresh start.

## Considered options

- **Keep `state.json` non-disposable, with backups.** Rejected: it contradicts the machine-state tier.
- **Add run identity to the ledger so runs can be re-adopted.** Rejected: it widens the ledger for a rare loss, and a stale session or pane is unsafe to reuse.
- **Persist question and answer text in the ledger.** Rejected: it reverses deliberate privacy stripping.
- **Mark ledger runs unverified and confirm each, or block start until the owner chooses.** Rejected: both add prompts for records that cannot be reused.

## Consequences

- The glossary entries for Agent run and Ledger change to match.
- `drover recover --ledger` still prints only an outline; rebuilding state from the ledger is not planned.
- The doctor check for a missing `state.json` must say what was lost. Its design belongs to the migration-check ticket.
- Owner-deleted history could reappear, because `ledger_deleted` lives in `state.json`. Ledger deletion needs its own decision (see "Ledger operations" on the map).
