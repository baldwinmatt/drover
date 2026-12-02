# Drover

Slices 01, 17, 18 and 19: see local Herdr panes, launch Claude Code runs, adopt running ones and answer their questions (single host). Projects and workstreams also have owner-set priority (slice 26).

```sh
cargo build
herdr --session drover-demo server &          # or any running named session
herdr --session drover-demo workspace create --label demo
./target/debug/drover hub --herdr-session drover-demo   # prints URL and login token
```

Open the printed URL, sign in with the token, create a project and workstream. `--herdr-session` is required;
Drover never falls back to another session. State lives in `<state-dir>/state.json` (default `./drover-data`).
Unix socket paths are limited to ~100 bytes: pass `--socket` if the state dir path is long.

Launch: in the UI, enter an absolute working directory on a workstream and press **Launch Claude Code**. Needs `claude` installed.

Adopt: in the live panes table, pick a workstream and press **Adopt** on a pane Herdr reports as `claude`. Drover records the pane's terminal and agent session. A run's **Verification** column says whether the live pane still matches; only a verified run offers **Focus pane**, and the hub re-verifies before acting. A reused, replaced or vanished pane is refused.

Questions: a launched run gets its own MCP server (`drover mcp`, config in `<state-dir>/mcp/<run-id>.json`) with `drover_report_status`, `drover_ask_question` and `drover_get_answer`. A question shows under **Agent questions** as *Waiting for owner*; answering saves it (*Answer saved*) and completes the agent's live wait, and *Delivered* appears once the tool result went out. If the wait ended first, the agent retrieves the saved answer by question ID. Adopted panes have no MCP server.

Trust dialog: if Claude Code asks to trust a new working directory, the run stays `launching` as **Waiting for owner** and offers **Open pane**. Answer in the pane; Drover sees the dialog close and moves the run to `running`, or to `unknown` if Claude Code left the pane. Drover does not answer it for you yet.

Priority: select a project or workstream and use the **+** / **−** buttons (or `+` / `-` keys) to move between `now`, `next`, `later`, and `parked`. New and older records default to `next`. The rail shows priority and sorts workstreams within each project. Priority persists across reloads and restarts; attention queue filtering and ordering arrive in slice 22.

## Tests

```sh
cargo fmt --check && cargo clippy --all-targets && cargo test
cargo build && (cd tests/browser && npm ci && npm test)   # headless Chrome UI test
```

The browser test uses the synthetic fake Herdr, so it needs only Chrome (`CHROME_PATH` overrides the lookup). CI runs both on every push to `main` and every pull request.
