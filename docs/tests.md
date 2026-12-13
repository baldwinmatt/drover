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
