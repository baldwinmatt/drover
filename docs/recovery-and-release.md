# Recovery and local release candidates

`state.json` is authoritative for projects, workstreams, run identity, questions/answers, attachments, acknowledgments, unresolved actions and last observations. The separate ledger supplies history. Back up private state securely; it contains prompt and question/answer text. Credentials and account files stay in their upstream tools.

Stop the hub before restoring its state. Restore `state.json` into a private state directory and start the hub with the original Herdr session and execution-host configuration. Keep live panes running. The hub reconstructs the queue and verifies the current pane, terminal and native session before offering controls. A missing ledger makes history unavailable, while current work remains available. A new login token is generated if the old token is absent; use the newly printed token. Missing generated MCP configs can be regenerated for new launches; an already connected bridge continues to use the same restored socket. Do not move an existing run's socket while its agent uses it.

The hub and spoke require state directories owned by the daemon user with group and other write permissions disabled. If you own an existing state directory with mode `0775`, run `chmod go-w -- /path/to/state-directory` and retry startup. Both also need `flock` and hard-link support on that filesystem; startup fails closed with an error naming the requirement (use a local `--state-dir` or `--socket`) rather than risk replacing a live listener. A socket's lease no longer records the device number, so remounting or re-attaching a volume does not strand the daemon's own stale socket.

On macOS and Linux, a hub or spoke refuses to replace a socket it cannot tie to a previous lease. If startup reports an unleased socket, stop the old hub or spoke, remove the exact socket path in the error, and retry. This can require a one-time cleanup on upgrade.

A successful start confirmed from the same spoke journal and native conversation can resume a never-attempted first task. The hub also checks recorded running conversations for that gap on startup. It uses the frozen launch prompt and persists an input intent before sending; any recorded input outcome prevents another attempt. Recovery requires a recorded native conversation and a fresh verified idle pane. Its readiness task uses a 60-second deadline and is coalesced per run; it does not keep retrying indefinitely. If the host remains offline or the pane stays busy beyond that window, the task remains **not submitted**. Make the verified pane ready, then restart the hub for the same guarded first submission. Do not manually enter the displayed frozen task: it remains owned by Drover and a later restart may submit it. No eventual automatic delivery without that recovery step is promised. A missing or changed native identity also withholds the task.

Uncertain launches and input are never repeated automatically. Reconnect the same spoke, inspect the recorded outcome and current verified pane, and let Drover reconcile. An uncertain launch keeps its map claim. Inspect **Unknown** outcomes before taking further action; no new launch is proof of the old launch failing.

## Files, locks and modes

The state directory (`--state-dir`, default `./drover-data` for the hub, `~/.drover/spoke` for a spoke) is created `0700`, must be owned by the daemon user and must not be group- or other-writable.

| File | Mode | Back up? | Notes |
| --- | --- | --- | --- |
| `state.json` | 0600 | Yes | Authoritative state; contains prompts and question/answer text. |
| `ledger.jsonl` | 0600 | Yes | History only; see ledger-only recovery below. |
| `auth-token` | 0600 | Optional | Login token; regenerated if absent. Do not copy it between hosts. |
| `mcp/` | 0600 files | No | Generated per-run MCP configs; regenerated for new launches. |
| `hub.lock` / `spoke.lock` | 0600 | No | Held while the daemon runs, so a second daemon cannot share the directory. |
| `hub.sock` / `spoke.sock` | 0600 | No | Unix sockets. Do not move or copy one while an agent uses it. |
| `.drover-<socket name>.lock` | 0600 | No | The socket's lease, beside the socket (for example `.drover-hub.sock.lock`). Needed to prove a stale socket is ours; do not restore it from a backup or copy it to another host. |
| `.dXX/` | 0700 | No | Short-lived staging directory beside the socket during bind; leftovers are safe to delete when no daemon runs. |
| Spoke: `spoke-id`, `journal.json`, `agent-state.json` | 0600 for the journal and agent state | Yes (spoke ID and journal) | The spoke ID is the host's identity: copying it to another host makes two spokes claim one identity. |

## Upgrading

- **State compatibility.** `state.json` carries no schema version. Open state written by a newer build only with that build or newer; an older build may not preserve fields it does not know. Keep a copy of `state.json` before upgrading; downgrading is not tested.
- **Browser sessions.** The session cookie is now `drover_session_<port>`; sign in once with the login token after upgrading. Sessions are in memory, so every hub restart also needs a new sign-in.
- **State directory.** It must be user-owned and not group- or other-writable (`chmod go-w`).
- **Sockets.** A hub or spoke refuses a socket without a lease (`Unleased socket at ...`). Stop the old daemon, remove that socket and retry.
- **Spoke protocol.** The protocol is 5 (was 4). A hub and spoke that differ refuse each other with "the spoke speaks protocol N but this hub needs protocol M"; upgrade Drover on the older side so both match.
- **API.** `GET /api/runs` is retired; use the versioned summary routes in [run-api](run-api.md).

## Hub socket connections

A socket client can close its write half after sending its request and still read
the reply, including for `wait_answer` and `decide_trust`. Closing the
connection cancels the pending request. A client that calls `shutdown` on both
halves but keeps the descriptor open is detected on Linux only; on macOS the
request is cancelled when the descriptor closes or `wait_ms` elapses.

## Ledger-only recovery

With private state and working files lost, preserve the surviving ledger and print a project outline:

```sh
drover recover --ledger /backup/ledger.jsonl > recovered-outline.json
```

This command reads only that ledger and writes JSON to stdout. It groups historical project/workstream names, run IDs and sanitized published HTTP(S) artifact/PR references. It does not fetch a reference, recreate sessions, recover private answers or replace `state.json`. An incomplete final record is skipped. Malformed complete records are skipped and preserved, with line-number diagnostics on stderr. The JSON field `skipped_records` counts malformed complete records. URLs with credentials, queries or fragments and local host paths are excluded from the outline. Referenced work products supply context for rebuilding the project manually.

The history index is disposable. It retains at most four snapshots with bounded SQLite caches and bounded response sizes. Every access verifies the captured ledger prefix by hashing its bytes twice, even when inode/size/timestamps match: some Linux filesystems preserve all those metadata fields across rapid same-size rewrites. This costs two reads of the fixed captured prefix, uses bounded memory, and reuses the existing index. Appends never extend the verification boundary or require a quiet writer. Scanning and verification run on a blocking worker independently of live controls. Replacement, truncation and confirmed prefix changes invalidate old cursors; an inconclusive observation retains the cursor for retry.

## Verification and packaging

Required checks:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
cargo build --locked
npm ci --prefix tests/browser
npm test --prefix tests/browser
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s tools -p 'test_*.py'
```

The Chrome suites chained by `npm test` in `tests/browser/package.json` (19 at the time of writing) exercise synthetic local/SSH endpoints, adapters, priority, workflow overrides, map claim-before-launch and lost-reply reconciliation, document comments/direction, private history and state-only acknowledgment recovery. These fixtures supplement actual upstream CLI acceptance; they do not establish support for untested native protocols.

Opt-in actual upstream CLI fixtures create only new named Herdr sessions and synthetic temporary state. They may consume your CLI provider usage. Install and authenticate upstream tools first:

```sh
node tests/acceptance/local.mjs                 # all three installed local CLIs
# Optional single CLI: node tests/acceptance/local.mjs claude
DROVER_ACCEPTANCE_REMOTE_CHECKOUT=/absolute/pretrusted-synthetic-checkout DROVER_ACCEPTANCE_SSH_TARGET=user@linux-host node tests/acceptance/mixed.mjs
# Linux single-host hub, accessed by the macOS browser through SSH:
DROVER_ACCEPTANCE_LINUX_LOCAL=1 DROVER_ACCEPTANCE_REMOTE_CHECKOUT=/absolute/pretrusted-synthetic-checkout DROVER_ACCEPTANCE_SSH_TARGET=user@linux-host node tests/acceptance/mixed.mjs
```

Before running `local.mjs`, launch each CLI once in a throwaway directory and dismiss any first-run or self-update prompt (for example choose "Skip until next version"). A pane blocked on a native request stops the run: Drover reports "<CLI> is waiting on a native request; open the pane to finish startup" and Herdr will not type into the pane. Codex native requests are Open pane only. Do not update the CLI to the latest version in the middle of acceptance; record the version you actually ran.

Before the SSH fixture, create a dedicated synthetic checkout on the execution host and complete its CLI trust prompt yourself through the pane. Mark that directory with a `.drover-acceptance-synthetic` file containing `synthetic-only`, and provide its absolute path with `DROVER_ACCEPTANCE_REMOTE_CHECKOUT`. The fixture writes only a new uniquely named child directory there. It sends no approval keys: an unaddressable startup approval stops the fixture for an operator step.

The SSH fixture uses an existing authenticated host; it installs nothing and retains upstream account files. Set `DROVER_ACCEPTANCE_SSH_BIN` for an SSH wrapper and `DROVER_ACCEPTANCE_REMOTE_BIN` for the candidate's remote absolute path. Both fixtures print a synthetic evidence directory and stop only the sessions/processes they created. The local fixture removes everything except `state.json` before each restart, then verifies native conversation continuity, reconstructed questions, attachments and delayed wake. Its separate ledger-only directory contains no state, tickets or scratch files.

After committing a reviewed candidate, prepare native archives locally with Python 3.9+:

```sh
python3 tools/package-release.py --revision COMMIT_SHA --out /tmp/drover-candidate-macos
```

The packager uses only that committed tree, explicitly selects the source tree's exact Rust pin for compiler, Cargo build and dependency metadata, uses Cargo.lock offline, bundles full dependency legal texts (LICENSE/LICENCE, COPYING, COPYRIGHT and NOTICE) and SQLite's source dedication, and records target, commit, toolchain, source/binary hashes and dependency inventory. The verified source archive carries `release-source.json` with its commit; importing it under another revision is rejected. The build and metadata collection use private temporary target directories regardless of inherited `CARGO_TARGET_DIR`. Conflicting Rust toolchain/compiler overrides are removed; encoded Rust arguments and shell-aware C flags preserve paths containing spaces. The output directory must be new. Source archive timestamps/ownership/order are normalized; the build recipe is pinned and reproducible from cached dependencies, but byte-identical native binaries across different toolchain installations/build paths are not promised.

Copy the prepared source archive to a native Linux host and verify its recorded SHA256. From its extracted source, build/package without importing Git history:

```sh
python3 tools/package-release.py --revision COMMIT_SHA --source-archive /tmp/drover-COMMIT_SHA-source.tar.gz --source-sha256 VERIFIED_SHA256 --out /tmp/drover-candidate-linux
```

Dependencies must already be cached (`cargo fetch --locked` prepares a new source checkout for an offline build). Python 3.9+ and a native Rust/C build toolchain are packaging dependencies. Do not substitute an emulated target result for native acceptance. Review `SHA256SUMS`, `manifest.json`, archive file lists, dependency legal texts, source and Git history together. The manifest requires **external owner provenance sign-off**; it never generates approval. Bind any owner decision externally to the exact candidate and archive hashes, without editing the approved source or artifacts. Only the owner can perform that final sign-off; these commands never publish, push, create a PR or send messages.
