# Browser login and startup

`drover open` starts or reuses the selected hub and signs your browser in. Repeated and concurrent calls use the same hub. Select a specific hub with `drover open --state-dir /short/private/state`.

## Where Drover keeps its files

With no flag, Drover uses three XDG tiers and never the working directory:

| Tier | Location (default) | Holds |
| --- | --- | --- |
| Config | `$XDG_CONFIG_HOME/drover` (`~/.config/drover`) | `registry.toml`, `config.toml`, `settings.toml`, optionally `github-tokens.json` |
| Machine state | `$XDG_STATE_HOME/drover` (`~/.local/state/drover`) | `state.json`, `hub.sock`, locks, `auth-token` |
| Ledger | `$XDG_DATA_HOME/drover` (`~/.local/share/drover`) | `ledger.jsonl` |

`--state-dir` (or `DROVER_STATE_DIR`) is one override root holding `config/`, `state/` and `share/` subdirectories. Every command (hub, open, service, wayfinder, launch) honours `DROVER_STATE_DIR` when `--state-dir` is absent; the flag wins.

- A running hub for that directory is reused; otherwise Drover starts one background hub using its persisted settings.
- A proposed Settings migration destination does not change the selected directory.
- Startup flag overrides stay frozen until that hub is explicitly restarted.
- `drover doctor` warns when the hub socket path is too long for a Unix socket and points to `--socket` (see [Long socket paths](#long-socket-paths)).

For an installed [native hub service](service.md), `open` starts or reuses that exact service and authenticates its native-manager PID. A service error requires fixing that installation; `open` does not create a competing unmanaged hub. Use `drover service stop` or `uninstall` with the same state directory before foreground recovery.

An occupied listen port is an error. Drover authenticates the selected hub over a private local socket; it never treats a response from a TCP port as proof that the selected hub is running. Startup errors are recorded in `<state tier>/hub-startup.log`. If a running hub predates this command, stop and restart it explicitly. This command does not install a service, restart an existing hub, or start/supervise Herdr. Keep Herdr running separately.

## Login tickets

Each invocation creates an in-memory, single-use login ticket valid for 60 seconds. The browser exchanges it for the session cookie described under [Browser access and security](#browser-access-and-security), then redirects to `/`, removing the ticket from the URL. Replayed, expired and pre-restart tickets create no session.

- If the browser cannot be launched, Drover prints the URL for manual use.
- Treat printed login URLs as private credentials; do not paste them into issue reports.
- Minting requires the selected state directory's private token and local Unix socket. There is no HTTP mint endpoint or run-scoped MCP mint capability.
- Tickets are never written into hub logs or durable state.

## Remote and headless access

On SSH connections and headless Linux, Drover prints the URL and does not launch a remote browser. Use `--no-browser` to request this explicitly. On your local computer, forward the printed port, for example `ssh -N -L '127.0.0.1:7878:127.0.0.1:7878' user@hub-host`, then open the separately printed local browser URL. The direct URL remains available for use on the hub.

- The local listener always binds explicitly to `127.0.0.1`; the remote target retains the hub's configured loopback address.
- The local port must be available. If you choose another local forwarding port, replace the port in the URL.
- For an IPv6-only hub, the remote target is `[::1]`, for example `-L '127.0.0.1:7878:[::1]:7878'`.
- Run `drover open` again if the ticket expires before the tunnel is ready.

## Manual recovery

Run `drover hub --state-dir /short/private/state` in the foreground to see its URL and private login token, or read `<state tier>/auth-token` privately for an already running hub. Open the normal `/` URL and use the token login form. Stop an unmanaged background hub explicitly using your OS's process controls before running a foreground replacement. Durable data and configuration remain in the selected state directory.

## Long socket paths

Unix socket paths are limited to about 100 bytes. For a long state-directory path, start the hub explicitly with `drover hub --state-dir /long/path --socket /short/hub.sock`. Browser login uses an adjacent socket of the same path length (for this example, `/short/hub.socl`), with its authenticated discovery locator stored privately in the selected state directory. Both socket paths must fit the platform limit. Subsequent `drover open --state-dir /long/path` reuses it.

## Herdr sessions

Hub and spoke use the host's normal Herdr instance by default; no dedicated named session is needed. Herdr must already be running.

Use `--herdr-session <name>` to target an existing named session. An unavailable override never falls back to another session. Drover records the selected session with each run. Restarting with the same selection preserves its identity; changing the selection leaves controls disabled for runs belonging to the previous session. Inherited Herdr pane targeting does not redirect Drover's configured selection.

To isolate a demo, explicitly create a **new named** test server and pass the same selection to Drover:

```sh
herdr --session drover-release-demo server &
herdr --session drover-release-demo workspace create --cwd /absolute/synthetic/checkout --label demo --no-focus
drover hub --state-dir /short/private/demo --herdr-session drover-release-demo
# Remote named-session override: drover spoke --herdr-session remote-demo
```

Only stop the named demo server you created. Never use a default or focused user session for automated acceptance.

## Browser access and security

The hub serves its web UI and API on `--listen` (default `127.0.0.1:7878`). The address must be a loopback address: the hub refuses to start otherwise. It prints the URL (`web UI: http://<address>`) and the login token at startup. For a remote owner browser, forward the port as above and open `http://localhost:7878`.

The hub enforces these rules on every browser-facing request:

- **Loopback Host only.** The `Host` header must be `localhost`, `127.0.0.1` or `[::1]` (optionally with a port). Anything else, including a non-loopback host name or an address reached through a reverse proxy, gets `403 Drover only answers on loopback host names`.
- **Same origin for changes.** A request that is not GET, HEAD or OPTIONS is refused with `403 Drover only accepts changes from its own page` unless any `Sec-Fetch-Site` header is `same-origin` or `none` and any `Origin` header is `http://` plus exactly the `Host` value. An `https://` origin therefore fails: do not put an https terminator in front of the hub. Requests without either header (command-line clients) are not browser cross-origin requests and are accepted if authenticated.
- **No framing.** Every response carries `X-Frame-Options: DENY` and `Content-Security-Policy: frame-ancestors 'none'`.
- **Session cookie.** Signing in sets `drover_session_<port>` (the hub's bound HTTP port) as `HttpOnly; SameSite=Strict; Path=/` and expires the old `drover_session` cookie. After upgrading from an older hub, sign in once. Sessions live only in the hub's memory: restarting the hub signs every browser out, and you sign in again with the token.
- **Session expiry and sign-out.** A session ends 8 hours after you last typed, clicked, tapped or scrolled in a Drover tab, and 7 days after sign-in however much you use it. The page's own polling and leaving a tab open do not count. A signed-out page shows the sign-in screen; sign in there, without reloading, and unsent text is still in place. **Sign out** ends the current browser's session and reloads the page. **Sign out everywhere**, in Settings, ends every browser's session and cancels unused sign-in links; it does not change the login token.

Known limitation: browsers do not separate cookies by port. Two hubs that bind the same port number on different machines, reached through different forwarded ports under one host name (for example `localhost` via `ssh -L`), share a cookie name and can sign each other out. Give each hub its own bound port, or use a different host name per hub, such as `127.0.0.1` and `localhost`.

## `registry.toml`

If `registry.toml` exists in the owner-data directory (with `--state-dir`, the `config/` directory under it), it holds your projects, workstreams and workflows, and `state.json` stops carrying them. Without the file, `state.json` stays authoritative and nothing changes.

The file is hand-editable TOML: `[[projects]]`, `[[workstreams]]` and `[[workflows]]` entries, each with an `id` you write yourself. Entry order is rank order. Drover never generates ids on load. Unknown keys are errors, except the reserved names `jobs`, `web_tunnel` and `ledger_backup`, which are kept untouched. A missing or duplicate `id`, an unknown key or a syntax error refuses hub start with the file, line and reason; the hub never rewrites a file it could not parse, and `drover doctor` reports the same error. The hub reads the file only at startup. When the UI later saves, it edits the file in place, so your comments, ordering and keys it does not own survive.

A run whose workstream id is missing from the registry is kept, not deleted. The overview lists it as a read-only "unknown workstream <id>" placeholder, and `drover doctor` warns. A registry entry with no runs is fine. Deleting `state.json` leaves the registry intact; only live runtime identity (runs, questions, claims, slug tombstones) is lost.

## Upgrading from the one-directory layout

A hub started on a directory that still holds `config.json`, `state.json` or `ledger.jsonl` with no tier files refuses to start and names the fix: `drover doctor --fix --yes`. The migration copies, converts, verifies and only then retires the old files (renamed to `drover-data.migrated-<date>`, or moved into that subdirectory of an override root); a failure removes what it created and leaves the old files in place. `--dry-run` prints the steps; without `--yes` the step is shown as "skipped, needs --yes". It is blocked while a hub holds the old lock or a service is installed: stop and uninstall the service first. The spoke keeps `~/.drover/spoke`.
