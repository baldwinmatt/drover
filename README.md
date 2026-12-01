# Drover

Slice 01: see a local Herdr session in Drover (single host, read-only panes).

```sh
cargo build
herdr --session drover-demo server &          # or any running named session
herdr --session drover-demo workspace create --label demo
./target/debug/drover hub --herdr-session drover-demo   # prints URL and login token
```

Open the printed URL, sign in with the token, create a project and workstream. `--herdr-session` is required;
Drover never falls back to another session. State lives in `<state-dir>/state.json` (default `./drover-data`).
Unix socket paths are limited to ~100 bytes: pass `--socket` if the state dir path is long.
