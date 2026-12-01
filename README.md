# Drover

Slices 01 and 17: see local Herdr panes and launch Claude Code runs (single host).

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
