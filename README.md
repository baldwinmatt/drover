# Drover

Slices 01, 17 and 18: see local Herdr panes, launch Claude Code runs and adopt running ones (single host).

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

## Tests

```sh
cargo fmt --check && cargo clippy --all-targets && cargo test
cargo build && (cd tests/browser && npm ci && npm test)   # headless Chrome UI test
```

The browser test uses the synthetic fake Herdr, so it needs only Chrome (`CHROME_PATH` overrides the lookup). CI runs both on every push to `main` and every pull request.
