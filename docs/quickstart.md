# Quickstart

Install Herdr and the desired coding CLI separately, then sign in using that CLI's normal login. Drover distributes neither their binaries nor account state. The [compatibility matrix](cli-compatibility.md) records the tested versions and modes.

Build the committed source with Rust 1.95.0 (the repository pins it):

```sh
rustup run 1.95.0 cargo build --locked --release
install -m 755 target/release/drover /your/bin/drover
drover --version
```

Local candidate archives contain `drover`, its documentation, Apache license, dependency license texts and a manifest. Compare the archive against `SHA256SUMS`, unpack into a new directory, then install that binary. Check the manifest's target matches your host. The candidate is ready for owner review; public publication requires the owner's provenance sign-off.

For each CLI you intend to use, install its upstream Herdr integration **on the execution host**. Native session identity is required for delayed answer wake. Screen detection alone is insufficient.

```sh
herdr integration install claude
# For the other installed CLIs:
herdr integration install codex
herdr integration install opencode
herdr integration status
herdr                    # open the host's normal instance
# In another terminal:
drover doctor --cli claude --checkout /absolute/project/checkout
drover open --state-dir /short/private/drover-state
```

The browser opens an authenticated loopback UI. Repeating `drover open` reuses this selected hub. See [browser login and startup](startup.md) for SSH access, browser-opening fallback and manual token recovery. Create a project and workstream. Enter the absolute checkout, choose the installed CLI, and launch. Complete a startup trust dialog only for a checkout you trust. Ask the agent to report status and use `drover_ask_question` with a choice and `wait_seconds: 1`. Let its turn finish, then answer in the browser. The answer is saved first; the verified idle conversation is prompted to retrieve it. **Delivered** means the MCP answer result was written, rather than merely that a wake was submitted. **Open pane** handles native requests outside the matrix's verified controls.

Check a launched local run's MCP prerequisites with the socket and run ID from this hub:

```sh
drover doctor --cli claude --socket /short/private/drover-state/hub.sock --run run_EXAMPLE
```

Doctor checks stdio catalog and hub-socket prerequisites independently. With --run it requires a running verified launched run and records the last-known run-scoped MCP report timestamp. A failed launch or a run that has never reported receives an unverified-connection remedy. Even a prior report does not prove that the CLI remains attached now; ask the agent to report status to confirm current communication. Doctor does not invoke agent tools or acknowledge answers. A missing run, disconnected socket or absent integration receives a named remedy. Use the generated per-run config; an adopted pane has no Drover MCP bridge.

## macOS hub and Linux execution host

Setup, upgrade, diagnostics and defaults for managed hosts live in [managed hosts](spoke.md); the steps below are the short path.

On Linux, install the same tested Drover source, Herdr and Claude Code, sign in locally, and install the Claude Herdr integration. Configure normal noninteractive SSH with host-key verification; keep account credentials on Linux.

```sh
# Linux, beside the host's normal Herdr instance:
herdr integration install claude
herdr
# Another Linux terminal:
drover doctor --cli claude --checkout /absolute/linux/checkout
drover spoke --state-dir /short/private/drover-spoke
```

On macOS:

```sh
drover doctor --cli claude --host user@linux-host --spoke-socket /short/private/drover-spoke/spoke.sock
drover hub --state-dir /short/private/drover-hub --host linux=user@linux-host --spoke-socket /short/private/drover-spoke/spoke.sock
```

Configure the project's Linux checkout and host in the UI, then preview and launch a workflow, map ticket or document run. `--remote-drover /absolute/path/drover` selects a remote binary outside PATH. Doctor checks SSH and the spoke protocol without saving a binding; the hub pins the first spoke ID and requires explicit rebind if it changes. After verifying a replacement spoke, use **Trust the new spoke** on the host to accept its identity and pin its Herdr target. If the same spoke unexpectedly reports a different target, restart it with the original Herdr configuration. Outages retain last-known state and disable host-dependent controls. A lost launch reply remains uncertain and is reconciled without repeating the launch.

The normal Herdr instance is the default. To isolate a demo, explicitly create a **new named** test server and pass the same selection to Drover:

```sh
herdr --session drover-release-demo server &
herdr --session drover-release-demo workspace create --cwd /absolute/synthetic/checkout --label demo --no-focus
drover hub --state-dir /short/private/demo --herdr-session drover-release-demo
```

Only stop the named demo server you created. Never use a default/focused user session for automated acceptance. For a remote owner browser, forward the hub's loopback port with SSH, e.g. `ssh -N -L 7878:127.0.0.1:7878 user@hub` (7878 is the default `--listen` port; see [Browser access and security](#browser-access-and-security)). See [recovery](recovery-and-release.md), [managed hosts](spoke.md), [maps and documents](maps-and-documents.md) and [artifacts](artifacts.md).

Finished runs can be cleared with **Archive** once their pane is gone and all questions and approvals are settled. Agents report completion with `drover_report_status({"message":"Finished the task","completed":true})`; ordinary progress reports clear that completion marker. A live pane or unknown host/run state blocks archive, even after completion. A gone run without completion offers **Archive anyway** with an explanation. Archive never exits or closes panes or resolves tickets, and preserves artifacts and history. **Exit** (with a confirm) sends the agent's own exit, waits up to 30 seconds for a verified exit, then closes its pane and archives the run unless a question, approval or other blocker applies; such a run sits in Finished with the reason shown. A never-started map run whose dispatch claim is not yet released retries the release first: a transient error blocks archive until the release is confirmed, and a permanent one needs **Archive anyway**, which abandons the claim and leaves the ticket claimed in its map until you free it there (see [maps and documents](maps-and-documents.md#dispatch)). Finished runs appear in a collapsed counted group; archived runs are hidden behind **Archived (n)** with **Restore**. Group preferences persist in this browser. Enable **Include archived** to find archived run names in the rail.

## Browser access and security

The hub serves its web UI and API on `--listen` (default `127.0.0.1:7878`). The address must be a loopback address: the hub refuses to start otherwise. It prints the URL (`web UI: http://<address>`) and the login token at startup. For a remote owner browser, forward the port with SSH (`ssh -N -L 7878:127.0.0.1:7878 user@hub`) and open `http://localhost:7878`; if you forward a different local port, use that port in the URL.

The hub enforces these rules on every browser-facing request:

- **Loopback Host only.** The `Host` header must be `localhost`, `127.0.0.1` or `[::1]` (optionally with a port). Anything else, including a non-loopback host name or an address reached through a reverse proxy, gets `403 Drover only answers on loopback host names`.
- **Same origin for changes.** A request that is not GET, HEAD or OPTIONS is refused with `403 Drover only accepts changes from its own page` unless any `Sec-Fetch-Site` header is `same-origin` or `none` and any `Origin` header is `http://` plus exactly the `Host` value. An `https://` origin therefore fails: do not put an https terminator in front of the hub. Requests without either header (command-line clients) are not browser cross-origin requests and are accepted if authenticated.
- **No framing.** Every response carries `X-Frame-Options: DENY` and `Content-Security-Policy: frame-ancestors 'none'`.
- **Session cookie.** Signing in with the login token sets `drover_session_<port>` as `HttpOnly; SameSite=Strict; Path=/` and expires the old `drover_session` cookie. Sessions live only in the hub's memory: restarting the hub signs every browser out, and you sign in again with the token.

## Browser session cookies

Browser sessions use a cookie named `drover_session_<port>`, using the hub’s bound HTTP port. After upgrading from an older hub, sign in once with the login token. The hub answers only on loopback host names and refuses cross-origin changes and framing; see [Browser access and security](#browser-access-and-security).

Known limitation: browsers do not separate cookies by port. Two hubs that bind the same port number on different machines, reached through different forwarded ports under one host name (for example `localhost` via `ssh -L`), share a cookie name and can sign each other out. Give each hub its own bound port, or use a different host name per hub, such as `127.0.0.1` and `localhost`.
