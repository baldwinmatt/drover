# Auto-close completed runs

Auto-close defaults to Off. Enable it per project in Settings; a workstream can inherit or explicitly override that preference. Settings lists only active projects and active workstreams; saving keeps the stored preference of any archived scope, which reappears with its prior value after Restore. It reuses the native Exit methods and process/target guards described in [Conversation controls](run-controls.md). Unsupported or unverified CLI, host, operating-system or profile cells remain **Not closed**, with a reason.

Auto-close applies only to agents launched from a map ticket, which are ephemeral by nature: they answer one ticket per session, so closing them saves tokens. Workstream-prompt, ticketless, adopted and document runs never auto-close, whatever the project or workstream preference says, and Settings only affects ticket runs.

A run qualifies only after reporting `completed: true` with `completion_outcome: "succeeded"` explicitly attesting that all required work/checks succeeded without a blocker or failure, tied to the current native conversation. Legacy reports without an outcome and explicit `unknown`, `blocked` or `failed` outcomes never enable auto-close. Further progress clears the success attestation. Explicit blocked/failed/unverified reports retain needs-attention behavior using the existing run priority admission. A qualifying run must also have no [wait](coordination.md#waits) still to fire or be delivered, no pending question, saved answer, native approval, owner dialog, unresolved input, reported blocker/failure or artifact/review follow-up. Document runs remain open for owner instructions. A dispatched run with missing source linkage cannot be treated as ticketless.

For map work, the hub freshly rereads the original registered authority, requires that exact ticket number to be resolved with a substantive Answer, and records the map revision and SHA256 ticket hash. Ticket metadata `Review before close: yes` excludes it; `no` or absent means no explicit ticket review requirement. Fenced, quoted, indented and comment-only example Answers do not establish eligibility. Ambiguous raw HTML before an Answer stays unverified rather than allowing an HTML example to authorize closing. Source bodies and question/answer text are not copied into decision evidence.

Eligible runs receive a 60 second grace. The run view shows the countdown, exact native Exit method, **Keep open** and **Close now**. Keep open is durable for that run. Close now and the timer both reread eligibility/source and reverify native identity immediately before using the same immutable Exit intent. A monotonic minimum prevents wall-clock changes from causing an early unattended exit.

A verified Exit by the owner cancels a pending grace; the run is then closed and is archived unless a blocker applies (see [Conversation controls](run-controls.md#exit-closes-the-pane)). New questions, follow-up activity, source/hash changes, native replacement or lost eligibility cancel the grace. When eligibility returns, a full new grace is required. On hub restart a pending grace is cancelled; fresh evidence starts a full new grace. If a native Exit intent already exists, its confirmed/not-sent/uncertain outcome is reconciled without automatically repeating it. Proven not-sent attempts may qualify for a new full grace under a new request ID; uncertain attempts never do. Keep open survives restart.

Auto-close does not archive/delete records, resolve tickets or release claims. Run/conversation identity and history remain. Each actual decision transition records rule results, source evidence, grace outcome, method and native outcome. Unchanged polling adds no duplicate decision. Compact run summaries omit full decision history; explicit controls reads and the run view expose it, and scoped ledger history retains typed, body-free decision evidence.

## Reproducing verification

Run formatting, strict Clippy, locked build and the full Rust suite in that order, stopping on the first failure:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -j2 -- -D warnings
cargo build --locked -j2
cargo test -j2 -- --test-threads=2
```

The focused library filters `auto_close` and `explicit_completion` cover eligibility/source parsing, transactional persistence, completion attestation and transport, pre-upgrade receipts, Resume phase boundaries, grace/Keep open and uncertain no-repeat. MCP wire tests require local Unix socket permission.

- `node tests/browser/auto-close.test.mjs` exercises a real hub/Chrome/Unix MCP and synthetic native PTY with controlled Herdr snapshots. It covers typed failures/legacy unknown, attention/priority, progress cancellation, source/identity races, owner actions, restart and controls-cache refresh. Add `--timed` for its full timer path; the bounded default uses Close now. Synthetic fixtures do not establish upstream capability parity.
- `HERDR_ENV=1 DROVER_CONTROL_LIVE_SESSION=<explicit-owned-session> node tests/browser/auto-close-live.test.mjs --wait-grace` dispatches a disposable map ticket to an actual owned Herdr/Claude (macOS), declares a synthetic successful completion, resolves the ticket, replaces the hub binary and restarts the hub, checks that Exit stays disabled until `/mcp reconnect drover`, then takes the native Exit after the full 60 second grace. Omitting `--wait-grace` exercises Close now. The caller must create and stop only its owned named session. The dispatch makes one small Haiku request; no other paid model work, default-profile or unmeasured OS/CLI parity is implied by these demonstrations.

Fixtures are original and contain no owner data or credentials. Keep exact candidate hashes, pass/fail logs, timestamps, screenshots and cleanup evidence in the authoritative local ticket evidence rather than treating these reproduction instructions as a passing release claim. The commander coordinates exclusive gates and independent Standards/Spec review before integration or tracker resolution.

Same-run Resume clears current completion evidence at begin/success, records a verified phase boundary, and resets auto-close only after verified binding while preserving durable Keep open and history. Old sender timestamps cannot establish success in that new phase. A definite pre-start refusal restores the prior attestation; uncertain starts leave it unverified.
