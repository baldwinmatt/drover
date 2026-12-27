# Doctor may run fixes only under explicit --fix

`drover doctor` has been read-only and has never run a remedy ([diagnostics](../diagnostics.md)). This ADR reverses that for one case: `drover doctor --fix` may run a fix from a fixed table. Everything else stays read-only: plain `drover doctor`, `GET /api/diagnostics` and Settings → Diagnostics never run a fix. Their `remedy` field is still a command for the owner to run.

This ADR records the design decided on 2026-12-07 with the owner (ticket 05). The Herdr integration fix, the vendor installers and the service PATH refresh are implemented. Plain `drover doctor` keeps the guarantee in `docs/diagnostics.md` without exception.

## Decision

- **Flags.** `--fix` runs fixes, `--yes` allows the confirm-class ones, `--dry-run` prints what would run. Without `--yes`, a confirm-class fix is printed as "skipped, needs --yes"; doctor never asks interactively.
- **A fix table, not `remedy` strings.** `--fix` runs only commands from a hard-coded table keyed on check name and outcome. It never executes a `remedy` or `guidance` value, which may carry host, path or CLI-output text. Each command is printed exactly as it will run.
- **Only what a check can already fail on.** Fixes cover failing checks that exist today. Creating directories, writing MCP config and creating a project checkout stay report-only; the per-run MCP config is generated at launch.
- **No `--yes` needed:** `herdr integration install <cli>`, and only after the Herdr version check passes.
- **`--yes` needed:**
  - The vendor installers for Claude, Codex and OpenCode. Before running one, doctor probes a short fixed list of per-vendor install locations; if the CLI is found there, it skips the installer and reports "installed but not on PATH".
  - The service PATH refresh, `service uninstall` then `service install`, only when the invoking PATH resolves the program. Both commands are printed first. It is skipped with a reason if an unmanaged hub holds the lock.
- **Order.** Herdr integration, then vendor installers, then the PATH refresh, since installers feed later checks. A failed or timed-out fix does not stop the rest; each fix has its own timeout.
- **Login never runs.** `--fix` only re-runs the read-only status probes ([CLI authentication](../cli-authentication.md)). It never touches SSH trust or credential files. The `remedy` for a `Missing` CLI authentication check points at the installer, not at login: a CLI that is not installed cannot be logged in.
- **No installer for Herdr or custom paths.** Herdr itself and custom executable paths get no installer fix; they stay report-only.
- **Remote hosts are not fixed.** With `--fix --host X`, fixes for the remote host are printed as bound `ssh` commands and never run, followed by "remote fixes not performed"; the spoke protocol does not change. Fixes for Local's own checks still run, so the invocation is not a whole-run dry run. `--host local` is refused with `--fix` as ambiguous, because remote rows could not be told apart from this machine's.
- **Output and exit status.** After the fixes, doctor re-checks. stdout stays the JSON array of that re-check, with no new fields. Progress, commands, results and a before/after summary go to stderr. Exit status is nonzero if and only if the re-check still has a Fail or Unable result; Warn and Pass exit zero.

## Considered options

- **Keep doctor strictly read-only and leave the owner to paste each remedy.** Rejected: the owner asked for the common repairs to be one command, and the table keeps the risk narrow.
- **Execute the `remedy` field.** Rejected: it is display text built from host and CLI details, and for a remote host it is a quoted `ssh` command. A fixed table is reviewable.
- **Interactive prompts.** Rejected: `--yes` keeps the command scriptable and its stdout parseable.

## Consequences

- The "does not run remedies" statement in `docs/diagnostics.md` and the `src/doctor.rs` module comment now carry the `--fix` exception; the read-only guarantee for the API and Settings is unchanged.
- Adding a fix means adding a table row and a test for it; a new fix that changes the meaning of the guarantee needs its own ADR.
- [ADR 0012](0012-a-standing-mcp-entry-serves-sessions-drover-did-not-configure.md) adds a fix that writes Claude Code's user configuration, for two Warn checks. It is an exception to "only what a check can already fail on" and to "writing MCP config stays report-only".
- Remote fixes need a later decision and, probably, a spoke operation, which ADR 0002 would then classify.
