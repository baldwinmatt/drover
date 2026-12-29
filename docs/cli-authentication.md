# CLI authentication and launch confirmation

Settings → Diagnostics includes an explicit **Re-check authentication** action. It runs CLI-owned status commands: Claude `auth status`, Codex `login status`, and OpenCode `auth list`. The result identifies its host, selected target, checkout/process context, observation time and method. Managed hosts check Claude Code, Codex and OpenCode through the configured spoke. Older spokes may return **Not supported on this host** for Codex and OpenCode. No login runs automatically and Drover does not inspect credential files.

Remote login instructions use the host's configured SSH executable and target, including custom wrappers. Each shell argument and the complete remote login command are quoted; local login instructions stay unchanged. Drover displays these commands for the user to run explicitly.

Only recognized signed-in/signed-out contracts become definitive. Malformed, unreadable, oversized, unsupported or timed-out evidence stays **Unable to determine**. A provider/account list, an API key being configured, and a status-loading error do not prove authentication. Raw CLI output, masked keys, account names and unknown JSON fields are discarded in memory; they are not returned or persisted. Login commands are constructed from the supported CLI and configured host, never from CLI output.

Observations expire after four minutes using both monotonic elapsed time and wall-clock checks. Explicit Re-check invalidates that host/target/CLI's cached results in sibling checkouts; the next launch checks its own context again rather than reusing the Diagnostics checkout's result. Older in-flight checks cannot restore those invalidated observations. Cache identity covers host/target, CLI, resolved executable image metadata, checkout, model/native resume arguments, inherited environment identity and profile configuration metadata. Environment values are hashed only in process; the public context ID is independently random. Configuration metadata is checked without reading its contents. The complete five-second refresh includes bounded metadata-worker admission/join as well as the child process. At most two metadata workers exist in the process; a canceled worker cannot start a CLI. Compatibility-help and status subprocess work share a four-second deadline inside that overall budget, with null stdin, bounded stdout/stderr and owned process groups terminated on completion or cancellation.

Every direct, workflow, source, Resume and Launch again request passes authentication admission before it can create or claim a run. Missing usable executables and definitive signed-out results established in the matching execution context are not bypassable. Accepted durable request IDs reconcile their existing receipt before another status check. Reconnect and outcome checks never admit or repeat a launch.

The CLI-owned preflight is an admission constraint for its selected host, target, checkout and probe context. A definitive **Signed out** result blocks launch and never offers Launch anyway; this labels the status process's result, not a claim that the independent native Herdr pane has the same environment or profile. A positive result launches at once: Drover trusts a signed-in CLI to be signed in in its native pane, so it adds no warning for the pane's environment. Merely including an argument in a cache key does not mean the status interface applied that argument. Known scope mismatches, including Codex environment-key authentication, and unapplied model/resume/profile arguments remain **Unable to determine**. Resume currently always has unapplied resume arguments, so its authentication status is conditional/inconclusive; the fixture covers explicit consent and unusable recorded images without claiming a definitive matching Resume status. An inconclusive check or verified alternative outside captured PATH requires **Launch anyway**, bound to that exact settings/target/context snapshot. An expired or changed snapshot must be checked and previewed again. The actual admission still requires a usable executable. The native launch adapter and its existing safety checks remain authoritative.

A signed-in launch has no confirmation to read back: if its reply is lost, reconcile it by the request ID of a workflow, source or continuation launch, or check Runs before launching again. Authentication confirmations are one use, runtime-only and bounded in number/lifetime. Duplicate confirmations return their existing result. A lost response stays unknown; **Check outcome** reads its result without resending. After a hub restart or expired confirmation, inspect Runs and any existing workflow/source/continuation receipt before creating a new launch.

## Owner API additions

- `GET /api/authentication/<host>?force=true` requests normalized observations. It changes no login or configuration.
- A launch can return HTTP400 with `authentication`, exact launch `preview` and optional `confirmation_id`. A missing confirmation ID means the launch is blocked.
- `POST /api/authentication/confirm` accepts only that opaque `confirmation_id`; it cannot change the preview. Its `result` is the original launch response.
- `GET /api/authentication/confirm/<id>` reads a cached result/in-flight state. It never retries a launch.

`drover wayfinder MAP TICKET` reconciles an accepted canonical request ID before looking up a fresh map or launch context. A new command uses the same source preview and authentication admission as the source form. Its challenge stores that complete source request; explicit confirmation cannot select another ticket or rebuild a new prompt under the old ID. Editing source launch fields dismisses an unconfirmed warning and requires a new preview. Once confirmation has been sent, outcome checks remain read-only and never repeat it.

The existing launch requests and accepted-ID receipts remain unchanged. Unix-socket clients receive the same structured challenge and can explicitly send `confirm_authentication`. These additions change fresh-launch admission, not historical receipt reconciliation.

Standalone `drover doctor` and the host diagnostics report include the same normalized authentication checks. Their context is the invoking process checkout/environment, independently labeled from any stored run or future launch. The dedicated Settings authentication panel additionally displays unsupported remote cells explicitly.

Configuration fingerprints include known settings files through up to64 checkout ancestors, explicit configuration-directory/file environment overrides, user settings and known system files, without reading contents. Unreadable metadata or an exceeded ancestor scope is inconclusive. Cloud/MDM policy, embedded-host settings, provider/server state and arbitrary CLI helpers are not enumerable; these stamps never establish native context parity. See [Claude settings scopes](https://code.claude.com/docs/en/settings), [Codex configuration](https://developers.openai.com/codex/config-basic/) and [OpenCode configuration](https://opencode.ai/docs/config/).

## Review and confirm from a terminal

An owner command that receives a pending authentication challenge can display its exact snapshot with:

```sh
drover launch-confirmation <confirmation-id> --state-dir ./drover-data
```

Returned launch replies are one JSON document on stdout, including refusals and authentication challenges. The immutable preview, read/check commands and explicit Launch anyway guidance go to stderr. A pending read-only confirmation returns JSON with `pending: true` and exits successfully; a refused launch still exits unsuccessfully.

This reads only. It shows the operation, workstream/agent kind, host/target, CLI/model, checkout, workflow revision, the initial task, normalized authentication reason, method and age. Resume is labeled explicitly and does not describe the prior task as being resent. It also reads an existing accepted/refused result before considering any fresh admission. A pending/in-flight or expired confirmation never triggers an automatic retry.

After reviewing that snapshot, the owner may explicitly consume it once:

```sh
drover launch-confirmation <confirmation-id> --state-dir ./drover-data --launch-anyway
```

Only the opaque confirmation ID is sent; this command cannot change the request, settings or prompt. The hub revalidates context and the existing receipt. Missing usable executables and matching-context definitive negatives cannot be overridden. Repeating the command reads its existing result. If the response is lost, omit `--launch-anyway` to check the outcome without sending input. After hub restart, inspect Runs and reconcile the original workflow/source/continuation request ID before preparing a new launch.

`--socket <exact-path>` selects an explicit hub socket; otherwise `--state-dir`, then `DROVER_STATE_DIR`, then `./drover-data` choose it. A shared owner-response presenter is available to launch commands so a challenge produces these ordinary review/confirmation commands rather than requiring raw Unix-socket JSON. The one-command map dispatch uses that presenter and the same immutable source authentication admission.

Before positional status arguments are allowed, Drover verifies a numeric installed version, a root help entry for auth/login, and a nested help entry for the exact status/list command. Unsupported or ambiguous help remains Unable and never invokes a guessed status command or prompt. These fixed metadata/help operations and the status command share the existing four-second subprocess-work bound inside the complete five-second refresh, with raw output retained only in memory. If context/executable resolution completes before that bound expires, a later interface/status timeout retains the verified context as an Unknown snapshot for explicit Launch anyway. If resolution itself is incomplete, no usable executable is claimed. Neither case reuses stale auth as a success.
