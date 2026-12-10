# Doctor migrates the legacy one-directory layout

Amends [ADR 0004](0004-doctor-may-run-fixes-only-under-explicit-fix.md). Decided with the owner on 2026-12-09 (XDG map, ticket 08).

## Decision

- **One new fix row.** `drover doctor --fix --yes` may migrate a legacy layout to the three tiers ([XDG map](../../.scratch/xdg-layout/map.md)). It is confirm-class: without `--yes` it is printed as "skipped, needs --yes". `--dry-run` prints the steps. There is no separate migrate command.
- **Narrow exception to ADR 0004.** The fix creates the tier directories and writes owner data, which 0004 kept report-only. This applies only to this fix. Every other fix, plain `drover doctor`, `GET /api/diagnostics` and Settings → Diagnostics are unchanged.
- **Detection.** `config.json`, `state.json` or `ledger.jsonl` sit directly in `./drover-data` or the override root, and no new-tier file exists yet.
- **Steps.** Create the tiers; copy and convert (`config.json` to `config.toml` and `settings.toml`, registry records to `registry.toml`, `state.json` and runtime files to the state tier, `ledger.jsonl` to the share tier); verify by size and by parsing with startup validation; rename the legacy dir to `drover-data.migrated-<date>` with a `MIGRATED.txt` pointer. That dir is the backup and Drover never deletes it.
- **Hub and service.** Refuse with a reason if a hub holds the legacy lock. If a service is installed under the old label, print `service uninstall` and `service install` and require it stopped first. Doctor stops nothing.
- **Failure.** A failed step removes what it created in the new tiers and leaves the legacy dir untouched; the rename is last. A rerun after success does nothing.
- **Hub startup.** The hub refuses to start on a legacy layout and names `drover doctor --fix --yes`.

## Consequences

- `docs/diagnostics.md` and the `src/doctor.rs` module comment need this exception when built.
- The fix table gains a row and a test for each step above and for rollback.
