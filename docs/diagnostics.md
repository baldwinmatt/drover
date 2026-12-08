# Host diagnostics

Open **Settings → Diagnostics**, select Local or a configured host, and choose **Run checks**. Results name the execution host, resolved Herdr target, context, method and observation time. **Re-check** makes a new read-only observation. Polling and reconnect do not rerun the checks. Changing the host configuration invalidates the prior snapshot; a failed refresh leaves any prior observations visibly last-known.

The four outcomes are **Pass**, **Fail**, **Warn** and **Unable to determine**. Each has text and a distinct icon. Totals count them separately; an inconclusive result never increases Pass. A warning describes a degraded context, such as a CLI missing from the captured service PATH. An unavailable host, timeout, unsupported diagnostic operation or unparseable version produces an explicit reason rather than a successful result. A configured Core target is displayed but cannot be probed through the TUI adapter. Invalid standalone remote options report the requested SSH host and an unverified target before any Local or SSH probe. An overall host-route timeout retains the stored target selected when the request started, even if Settings changes while it is pending.

For spoke setup, upgrade and the version-skew error, see [managed hosts](spoke.md#diagnostics).

Checks cover executable versions, Herdr integrations and the exact selected session, registered project checkouts, and MCP initialization/catalog prerequisites. Local results also identify the hub-socket prerequisite and installed service environment. Remote results use the existing configured SSH/spoke route and pin, with strict host-key verification and no saved binding or trust update. Remote CLI checks cover Claude; Codex and OpenCode are not supported on remote hosts. An old spoke that lacks the optional diagnostic operation stays Unable to determine; nothing falls back to Local.

Doctor does not start agents or sessions, change setup, read credential files, or run remedies. The one exception is the explicit `drover doctor --fix` described in [ADR 0004](adr/0004-doctor-may-run-fixes-only-under-explicit-fix.md), which runs only commands from a fixed table. Plain `drover doctor`, `GET /api/diagnostics` and Settings → Diagnostics stay read-only. Version and integration probes do not establish CLI authentication or a currently attached MCP client. Authentication checks use CLI-owned status commands and normalized, bounded replies; launch policy and exact preview-bound confirmation are described in [CLI authentication](cli-authentication.md). `guidance` contains explanatory prose. `remedy` contains only a shell command for the exact execution host, with a quoted SSH prefix for remote results. Neither is executed automatically, and `--fix` never runs either value; it runs only its own fixed table. A CLI authentication check that reports the CLI **Missing** points at the vendor installer, not at login, because a CLI that is not installed cannot be logged in. A failed CLI probe offers an optional vendor installer for macOS/Linux; first check the reported cause and execution PATH. Custom executable paths and Herdr get exact quoted executable verification commands, with separate guidance to restore or select the intended path. A service PATH discrepancy offers status for the exact state directory; installing a CLI elsewhere does not update an existing service environment.

The displayed standalone installers follow the official [Claude Code setup](https://code.claude.com/docs/en/setup), [Codex CLI](https://learn.chatgpt.com/docs/codex/cli), and [OpenCode](https://opencode.ai/docs/) instructions (checked December 4, 2026). They require `curl` and the indicated shell. Review vendor platform/version choices before installing; the OpenCode command currently selects v2. These commands make no authentication or runtime-control claim.

## CLI compatibility

The existing stdout contract remains a JSON **array of checks**:

```sh
drover doctor --cli claude --checkout /absolute/project
drover doctor --socket /private/state/hub.sock --run run_EXAMPLE
drover doctor --state-dir /private/state
```

`--state-dir` explicitly selects the service installation to inspect. A socket path alone is not assumed to identify its parent directory as service state. Standalone CLI probes identify their own selected session separately from stored hub/run targets; they never retarget those records.

Each check adds authoritative `outcome` (`pass`, `fail`, `warn`, `unable_to_determine`), `host`, `target`, `context`, `method`, `observed_ms` and optional `remedy` (command) and `guidance` (prose), while retaining `check` and bounded `detail`. The legacy `ok` field is deprecated and means **Pass only**. It is false for Fail, Warn and Unable to determine, preserving conservative array consumers such as `checks.every(c => c.ok)`.

Separate Pass/Fail/Warn/Unable totals go to **stderr**, leaving stdout parseable as before. Exit status is zero when there are only Pass/Warn results, and nonzero when any Fail or Unable result remains. Consumers needing the four-way distinction should read `outcome`; successful process exit does not mean every check passed.

## Bounds and privacy

Subprocesses have a five-second bound, with at most 64 KiB stdout and 4 KiB stderr. Version results retain only a parsed numeric version, discarding unrelated output. Failure details redact sensitive lines and remove terminal controls. Raw authentication output is discarded in memory after whitelisted normalization; it is never returned, logged or persisted. Provider lists, configured keys and unreadable/unknown replies remain inconclusive. Filesystem observations run in bounded workers without reading checkout contents. Reports include at most 32 checkout observations and 64 checks; an exceeded report limit adds an inconclusive item rather than silently passing omitted work. Details and remedies have separate size limits. Commands over 600 characters or containing control characters are omitted in full with limitation guidance; executable commands are never shortened or rewritten.

`GET /api/diagnostics/<configured-host-id>` is authenticated and returns `{ "ok": true, "diagnostics": { "checks": [], "totals": {}, "observed_ms": 0 } }` using the same check model. The host route has a 30-second overall bound. The browser retains snapshots only for their host/settings/target context and validates totals against the returned outcomes. An environment not visible to this process is never described as the owner's interactive shell. Service PATH comparisons inspect captured installation metadata and verified executable locations in the invoking process; they do not source shell profiles or query/change the native service manager.

## Verification

```sh
cargo test doctor -- --test-threads=2
node tests/browser/doctor.test.mjs
```

The browser fixture uses an owned hub and synthetic dependencies by default. It covers exact metadata/totals, explicit re-check, timeout, privacy, remote failure without Local fallback, unsupported target and retained settings edits. `--live-herdr` requires `HERDR_ENV=1` and an explicit coordinated verification window: it creates only a unique empty owned session, never a coding-agent turn. A failed fixture retains state and any owned native session for inspection. Native service PATH verification requires an independently reviewed disposable service fixture; ordinary tests never install a user service.

## `drover doctor --fix`

`--fix` observes, runs the fixes its hard-coded table has for the failing checks, then re-checks. `--yes` also allows confirm-class fixes; without it they are printed as "skipped, needs --yes" and doctor never prompts. `--dry-run` prints each command as "would run" and runs nothing. `--yes` and `--dry-run` require `--fix`. The table is keyed on check name and outcome and never executes a `remedy` or `guidance` value.

Implemented fix: `herdr integration install <cli>` for a failed `<cli> session integration` check, only when the Herdr version check passed on the same host; it needs no `--yes`. Each command is printed before it runs, each fix has its own timeout (60 s), and a failed or timed-out fix does not stop later ones. A fix runs in its own process group and a timeout kills the whole group; its captured output is capped at 8 KiB per stream. Implemented fix: the vendor installer for a failed `claude version`, `codex version` or `opencode version` check on this machine. It needs `--yes`; without it the exact command is printed as "skipped, needs --yes". Before running it, doctor probes fixed install locations under `$HOME` (Claude: `.local/bin/claude`, `.claude/local/claude`; Codex: `.local/bin/codex`, `.codex/bin/codex`; OpenCode: `.opencode/bin/opencode`, `.local/bin/opencode`). These six locations are chosen, not verified against the vendors' installers. An executable file found there (a symlink to one counts, and is not canonicalized) means the CLI is installed but not on PATH: doctor prints "installed but not on PATH" with the path and does not run the installer, with or without `--yes`. The installer is the same official command as the `remedy`, run as `bash -c 'set -o pipefail; <command>'` so a failed download fails the fix, with a 300 s timeout; a failed or timed-out installer is reported and later fixes still run. Only a failed check qualifies (an inconclusive probe is never reinstalled), and a failed check includes a CLI that is on PATH but fails its version command, which `--yes` therefore also reinstalls. `$HOME` must be a non-empty absolute path: otherwise the installer is printed as "skipped, cannot probe install locations: HOME is not an absolute path" and not run, even with `--yes`. Herdr and custom executable paths have no installer, and no login is ever run. For `--host X` the installer is printed as a bound `ssh` command and never run, and remote install locations are not probed. The service PATH refresh is a later slice and is not yet implemented.

stdout is the JSON array of the re-check, with no new fields (without any fix having run, it is the first observation). Progress, commands, results and a Before/After totals summary go to stderr. Exit status is nonzero if and only if the final result still has a Fail or Unable to determine check; Warn and Pass exit zero.

With `--host X`, `--fix` still runs the fixes for Local's own checks. Fixes for the remote host are only printed as bound `ssh` commands, never run, followed by "remote fixes not performed". The remote Herdr executable in those commands is the default `herdr`. `--host local` is refused with `--fix` because remote rows could not be told apart from this machine's.
