# Tests

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
cargo build && (cd tests/browser && npm ci && npm test)   # headless Chrome UI test
```

The browser test uses the synthetic fake Herdr, so it needs only Chrome (`CHROME_PATH` overrides the lookup). CI runs both on every push to `main` and every pull request.

## Run-controls browser tests

The opt-in native browser test launches an actual Claude run through Drover into an explicitly owned Herdr session with a workspace. It requires an already trusted checkout, sends no model work prompt, waits for native initialize and current process proof, clicks Exit in Chrome and checks pending-question retention. It never answers a trust or native approval. The demo alone forwards through a real-Herdr adapter adding Claude `--strict-mcp-config`, keeping unrelated configured MCP workers out of the owned test group. Default owner launches containing extra MCP workers remain conservatively disabled; production arguments/config are unchanged. Create the isolated session/workspace, then run:

```sh
DROVER_CONTROL_LIVE_SESSION=<owned-session> \
DROVER_CONTROL_LIVE_CWD=<already-trusted-checkout> \
DROVER_EVIDENCE_DIR=/tmp/drover-controls-evidence \
node tests/browser/run-controls-live.test.mjs
```

The normal `run-controls.test.mjs` uses controlled Herdr observations with the actual hub and Chrome, plus a clearly synthetic native client in an owned PTY connected through real Drover MCP bridges. It covers busy/approval refusal, delayed confirmation without a changed overview, immutable request IDs, changed panes, lost replies, restart, explicit reconciliation, retained questions and actual Markdown map-claim preservation. It also proves PATH/tool-text mismatch refusal, missing/adopted proof refusal, and delayed-old-handshake refusal after a same-terminal foreground replacement while the old process remains alive. Synthetic evidence is separate from the measured native matrix.

## Map browser tests

After building Drover and preparing the browser-test dependencies, run:

```sh
node tests/browser/map-frontier.test.mjs
node tests/browser/build-commander.test.mjs
node tests/browser/planning.test.mjs
node tests/browser/artifact-map-context.test.mjs
node tests/browser/map-lifecycle.test.mjs
```

The focused map fixture checks every ticket type, direct owner decisions, progress/frontier counts, persisted disclosures, denied storage, changed source and failed refreshes against original synthetic Markdown. The planning regression includes a real disclosure click immediately followed by render, preserving both open and closed states, actual field focus and the reading position. Run just that regression prefix with `MAP_GROUP_ONLY=1 node tests/browser/planning.test.mjs`.

For a bounded smoke against installed Herdr, run from an actual Herdr-managed pane (`HERDR_ENV=1`):

```sh
LIVE_HERDR=1 DROVER_EVIDENCE_DIR=/absolute/private/evidence \
  node tests/browser/map-frontier.test.mjs
```

The fixture creates its own short unique named session and empty workspace, records the returned workspace/pane IDs, and gives the hub a read-only adapter that permits only that session's snapshots. It previews work and records a synthetic owner answer; it starts no agent CLI and sends no pane input. This proves local map rendering and source safeguards with a real Herdr observation, without establishing native conversation controls, conversation forks, remote-host behavior or model compatibility. Startup stderr and the last readiness-probe error are saved when an evidence directory is supplied. The owned server is stopped on exit; preserve its session evidence and remove only its verified metadata without following the shared-agent socket symlink.

`DROVER_BINARY=/absolute/path/to/drover` selects an explicitly built binary for the focused fixture. Keep its source revision and binary hash with the demo evidence. `CHROME_PATH` selects the installed Chrome/Chromium executable.

## Flake rate

`tools/flake-rate.py` measures how often one browser suite passes. It runs `node tests/browser/<suite>.test.mjs` the given number of times, optionally beside busy-loop processes that compete for the CPU, and prints JSON. Build first (`cargo build --locked`, `npm ci` in `tests/browser`); it exits 1 with a message if the debug binary or `tests/browser/node_modules` is missing, if the suite is unknown, or if `--runs` is below 1 or `--load` is negative. Each run is its own process group, killed whole on timeout so Chrome and the hub cannot leak into the next run.

```sh
python3 tools/flake-rate.py --suite desktop-layout --runs 20 --load 48 > flake.json
# or, from tests/browser: npm run flake-rate -- --suite desktop-layout --runs 20 --load 48
```

What is counted:

- `tests.<suite>`: `passes` and `failures`, one per run, exit status 0 meaning pass. The runner does not retry, so there is no retry count.
- `tests.<check>`: only for suites whose last stdout line is JSON with a `checks` array. `passes` counts passing runs that listed the check; `missing` is the other runs. A failed run reports no checks, so its failure is recorded against the suite, not against a check.
- `failure_reasons` groups failed runs by the first `...Error: message` line, or the last output line; `failures` lists the run numbers. A timeout is recorded as `timeout after Ns`.
- `date`, `commit` and `dirty` (true if the working tree had uncommitted changes). Record baselines from a clean tree.

The fixed sleeps, retry loops and wait budgets in `tests/` and `src/daemon/test_support.rs` were inventoried with file and line for the deterministic-tests slices. The inventory is kept locally by the maintainer, not in this repository.

### Flaky browser suites (deterministic-tests slice 02)

Measured on 2026-12-19 on a shared macOS machine, with `python3 tools/flake-rate.py --suite <name> --runs N --load 16`. Other lanes' browser runs were using the machine: the load average was 95 to 155 during the "before" runs (`uptime`) and 2 to 4 at the start of the "after" runs of the fix round, rising to 180 by the end of the fix-round runs when other work started. The review-fix "after" runs used 10 runs at `--load 16` each, in the order `auto-close`, `history`, `owner-prompt-delivery`, on that varying load. The ticket asked for 30 runs; the counts are smaller. **The "after" counts are not comparable to the "before" counts and do not bound a flake rate:** the samples are small, the machine load differed, and 10 of 10 has a 95% lower bound of about 69%. They are evidence that a cause was removed, not that the rate is zero. Re-measure with 30 runs on a quiet machine before relying on them.

| Suite | Before (at `ea46a79`) | Cause | After |
|---|---|---|---|
| `owner-prompt-delivery` | 2 of 5 passed; 3 `Node is detached from document` | Seen: `page.click` looked a button up, then a page re-render replaced it before the click. Now `clickStable`, which re-resolves the element on a detach and still uses a real pointer. | 10 of 10 first round; 10 of 10 after the review fixes |
| `history` | 7 of 9 passed (cut off); 1 `the actual pressed link must be witnessed before refresh`, 1 300 s timeout | Reasoned from the failure: the two-second poll re-rendered between the hit test and the real mouse press. The scroll and hit test are one browser task, and the poll is stopped and its read drained until the release; the real `page.mouse` press is kept. | 10 of 10 first round; 10 of 10 after the review fixes |
| `auto-close` | 5 of 5 (no `ENOTEMPTY` seen) | **Reasoned, not reproduced.** The one `ENOTEMPTY` was seen once in another lane. Teardown removed the directory while stand-ins or fixtures could still write. | 10 of 10 first round; 10 of 10 after the review fixes |
| `run-controls`, `settings`, `continuations`, `desktop-layout` | 5 of 5 each | No failure reproduced, so nothing was changed. | not changed |

What each converted wait observes, and what the old sleep guarded:
- `history`, pressed link: the poll is stopped and `refreshing===0` before the link's position is read. I could not make this red on demand: leaving the poll running at 15 ms gave 3 of 3 passes. Its evidence is the baseline failure only.
- `history`, before the ledger-only change: replaces a 4.2 s sleep that let earlier poll reads finish. The test now counts completed page refreshes and waits for two to finish after the section is shown. Proof it can fail: with the poll stopped, this wait ends in `TimeoutError: Waiting failed: 15000ms exceeded`. With this wait and the pressed-link poll stop both removed, 1 of 20 runs failed (`history-only refresh moved duplicate link focus`) at load 16 on a busy machine.
- `owner-prompt-delivery`, after the delivered state: a 4.5 s pause was deleted. It guarded nothing the preceding wait for the `delivered` card does not already establish. With the hub's pane forced `blocked` there, the next steps fail with `TimeoutError: Waiting for selector [data-owner-prompt][data-owner-prompt-state="queued"] failed`, so the test still depends on that state.
- `auto-close` teardown: the hub (every restart too) and each native-client manager lead their own process group and are killed together. The native fixture runs under `pty.fork()`, which starts its own session, so its pid is recorded and killed by pid. Waiting for a leader's exit is bounded at 10 s and fails loudly. Exit and SIGINT/SIGTERM handlers kill the groups if the runner dies.

Fixed waits and loops that remain, not changed by this slice:
- `owner-prompt-delivery`: `pause(3500)`, `pause(4500)` (line 119) and `pause(6500)`, which prove that something does not happen, and the `until` loop with a 100 ms pause.
- `auto-close`: two `pause(2500)` negative-proof sleeps, the `phase` and `attested` loops (200 tries), the dispatch loops (100 tries), the race-entered loop with `pause(10)`, and the hub start-up loop with `pause(100)`.
- `history`: the hub start-up and similar `waitFor*` budgets.
- Not fixed: the single `run-controls` failure ('verified continuing idle clears resolved approval') and the one-off `settings` and `continuations` detached-frame failures did not reproduce here. The `run-controls` check reads the state file right after a summary read; if the hub's five-second Herdr call timed out under load the marker would stay set, which is unproven.

### Rust test timing (deterministic-tests slice 03)

- **E2E wait helper.** `poll_until`, `poll_until_every` and `poll_until_eq` in `tests/e2e/common.rs` replace the hand-written `deadline` + `sleep` loops, and the older `wait_for_state` and `wait_until` now call the same function, so there is one timeout message style. A probe returns `Ok(value)` or `Err(observed)`; on timeout the panic names what the test waited for and the last value seen (`timed out after 10s waiting for <label>; last observed: <value>`). Two unit tests cover the success value and a timeout message that carries the label and the last observed value. 23 sites use it: all 15 positive waits in `agents.rs` (including the batch-delivery wait), the launch and question waits in `common.rs`, and the settled-run and replaced-run waits in `launch.rs`. The 20-site target was for `agents.rs` alone, which has 15; the rest are elsewhere.
- **Left as they are on purpose:** `assert_call_counts_stay`, the 3.5 s "keep waiting" sleep in `launch.rs` and the observation window in `maps.rs`, which watch that something does not happen; the process-exit and spoke-hello loops in `common.rs`, which read a child's exit status as well as a condition; and `priority_workflows.rs`, `github.rs` and `remote.rs`, which this slice does not own.
- **`cli_auth` leader budgets.** The four `a_timed_out_leader_*` tests gave the leader a real 3 s budget and waited it out. The budget is a `tokio::time::timeout_at`, so each test now freezes the clock (`freeze_clock_until_leader_deadline`) once everything that needs real time has happened: the probe is blocked, the marker files exist, any re-check has finished and, in the first test, the waiter is queued behind the flight. The runtime then jumps to the leader's deadline when idle. This does not shrink the real-time window before the freeze, so under extreme load a leader can still time out early, as before. The first test originally froze the clock before its waiter had queued; with the queue wait removed, the waiter was not queued at the freeze in 30 of 30 runs and the test still passed, so it was not testing a queued waiter. `until_queued` waits on the flight lock's reference count. The three tests that make a real call afterwards `resume()` the clock. `cargo test --lib a_timed_out_leader -- --test-threads=1` took 13.01 s before and 0.87 s after (load average 3.7 and 5.0).
- **Flake rate.** `tools/flake-rate.py --cmd '<command>'` now runs any command under load, so the built `e2e` binary can be measured. I ran the built `e2e` binary (`agents::` and `launch::`, 59 tests) with `--cmd`, 10 runs each beside 16 busy loops, before and after the conversion (2026-12-19, other lanes' work on the machine; load average 5.6 at the start, 45 after the first batch, 55 after the second). Result: **9 of 10 before and 9 of 10 after**, each with one run failing as `test result: FAILED. 58 passed; 1 failed`. The reason column does not say which test failed, so I do not know whether it is the same test, or one of the converted waits. A 20-run follow-up of the after binary under the same load passed 20 of 20. These numbers are far too small and noisy to say anything about flakiness or speed: they show neither an improvement nor a regression, and the wall times (not compared here) were taken under 45 to 55 load from other work. Treat the conversion as a diagnostics change (timeouts now say what was awaited and what was last seen), not a measured stability or speed gain.
