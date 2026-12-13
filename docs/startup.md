# Browser login and startup

Run `drover open` from the same directory each time, or select a hub explicitly with `drover open --state-dir /short/private/state`. With no flag, Drover uses three XDG tiers and never the working directory: config in `$XDG_CONFIG_HOME/drover` (default `~/.config/drover`: `registry.toml`, `config.toml`, `settings.toml`), machine state in `$XDG_STATE_HOME/drover` (default `~/.local/state/drover`: `state.json`, `hub.sock`, locks, `auth-token`) and the ledger in `$XDG_DATA_HOME/drover` (default `~/.local/share/drover`: `ledger.jsonl`). `--state-dir`/`DROVER_STATE_DIR` is one override root holding `config/`, `state/` and `share/` subdirectories. Every command (hub, open, service, wayfinder, launch) also honours `DROVER_STATE_DIR` when `--state-dir` is absent; the flag wins. `drover doctor` warns when the hub socket path is too long for a Unix socket and points to `--socket`. Drover reuses that directory's running hub, or starts one background hub using its persisted settings. Repeated and concurrent calls use the same hub. A proposed Settings migration destination does not change the selected directory. Active startup flag overrides remain frozen until that hub is explicitly restarted.

For an installed [native hub service](service.md), `open` starts or reuses that exact service and authenticates its native-manager PID. A service error requires fixing that installation; `open` does not create a competing unmanaged hub. Use `drover service stop` or `uninstall` with the same state directory before foreground recovery.

An occupied listen port is an error. Drover authenticates the selected hub over a private local socket; it never treats a response from a TCP port as proof that the selected hub is running. Startup errors are recorded in `<state tier>/hub-startup.log`. If a running hub predates this command, stop and restart it explicitly. This command does not install a service, restart an existing hub, or start/supervise Herdr. Keep Herdr running separately.

Each invocation creates an in-memory, single-use login ticket valid for 60 seconds. The browser exchanges it for the existing HttpOnly, SameSite=Strict session cookie, then redirects to `/`, removing the ticket from the URL. Replayed, expired and pre-restart tickets create no session. Browser-launch failure prints the URL for manual use. Treat printed login URLs as private credentials; do not paste them into issue reports. Minting requires the selected state directory's private token and local Unix socket; there is no HTTP mint endpoint or run-scoped MCP mint capability. Tickets are never written into hub logs or durable state.

On SSH connections and headless Linux, Drover prints the URL and does not launch a remote browser. Use `--no-browser` to request this explicitly. On your local computer, forward the printed port, for example `ssh -N -L '127.0.0.1:7878:127.0.0.1:7878' user@hub-host`, then open the separately printed local browser URL. The direct URL remains available for use on the hub. The local listener always binds explicitly to `127.0.0.1`; the remote target retains the hub’s configured loopback address. The local port must be available; if you choose another local forwarding port, replace the port in the URL. For an IPv6-only hub, the remote target is `[::1]`, for example `-L '127.0.0.1:7878:[::1]:7878'`. Run `drover open` again if the ticket expires before the tunnel is ready.

Manual recovery remains available: run `drover hub --state-dir /short/private/state` in the foreground to see its URL and private login token, or read `<state tier>/auth-token` privately for an already running hub. Open the normal `/` URL and use the token login form. Stop an unmanaged background hub explicitly using your OS's process controls before running a foreground replacement. Durable data and configuration remain in the selected state directory.

For a long state-directory path, start the hub explicitly with `drover hub --state-dir /long/path --socket /short/hub.sock`. Browser login uses an adjacent socket of the same path length (for this example, `/short/hub.socl`), with its authenticated discovery locator stored privately in the selected state directory. Both Unix socket paths must fit the platform limit (approximately 100 bytes). Subsequent `drover open --state-dir /long/path` reuses it.

## `registry.toml`

If `registry.toml` exists in the owner-data directory (until the tier defaults switch on, the state directory itself), it holds your projects, workstreams and workflows, and `state.json` stops carrying them. Without the file, `state.json` stays authoritative and nothing changes.

The file is hand-editable TOML: `[[projects]]`, `[[workstreams]]` and `[[workflows]]` entries, each with an `id` you write yourself. Entry order is rank order. Drover never generates ids on load. Unknown keys are errors, except the reserved names `jobs`, `web_tunnel` and `ledger_backup`, which are kept untouched. A missing or duplicate `id`, an unknown key or a syntax error refuses hub start with the file, line and reason; the hub never rewrites a file it could not parse, and `drover doctor` reports the same error. The hub reads the file only at startup. When the UI later saves, it edits the file in place, so your comments, ordering and keys it does not own survive.

A run whose workstream id is missing from the registry is kept, not deleted. The overview lists it as a read-only "unknown workstream <id>" placeholder, and `drover doctor` warns. A registry entry with no runs is fine. Deleting `state.json` leaves the registry intact; only live runtime identity (runs, questions, claims, slug tombstones) is lost.


## Upgrading from the one-directory layout

A hub started on a directory that still holds `config.json`, `state.json` or `ledger.jsonl` with no tier files refuses to start and names the fix: `drover doctor --fix --yes`. The migration copies, converts, verifies and only then retires the old files (renamed to `drover-data.migrated-<date>`, or moved into that subdirectory of an override root); a failure removes what it created and leaves the old files in place. `--dry-run` prints the steps; without `--yes` the step is shown as "skipped, needs --yes". It is blocked while a hub holds the old lock or a service is installed: stop and uninstall the service first. The spoke keeps `~/.drover/spoke`.

## Opening a hub and Herdr sessions

Create a project and workstream in the browser. `drover open --state-dir /short/private/state` selects a different hub. Repeat calls reuse its active configuration. See [browser login and startup](startup.md) for headless access and manual recovery. Hub and spoke use the host's normal Herdr instance by default; no dedicated named session is needed. Herdr must already be running.
Use `--herdr-session <name>` to target an existing named session. An unavailable override never falls back to another session. State lives in `<state-dir>/state.json` (default `./drover-data`).
Unix socket paths are limited to ~100 bytes: start `drover hub --socket /short/hub.sock` explicitly if the state dir path is long; browser login uses an adjacent socket of the same path length.

For an isolated named-session demo, keep the override explicit on both commands:

```sh
herdr --session drover-demo server &
herdr --session drover-demo workspace create --label demo
./target/debug/drover hub --herdr-session drover-demo
# Remote named-session override: drover spoke --herdr-session remote-demo
```

Drover records the selected session with each run. Restarting with the same selection preserves its identity; changing the selection leaves controls disabled for runs belonging to the previous session. Inherited Herdr pane targeting does not redirect Drover's configured selection.
