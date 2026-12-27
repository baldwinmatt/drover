# Quickstart

## Install

Install Herdr and the desired coding CLI separately, then sign in using that CLI's normal login. Drover distributes neither their binaries nor account state. The [compatibility matrix](cli-compatibility.md) records the tested versions and modes.

Build the committed source with Rust 1.95.0 (the repository pins it):

```sh
rustup run 1.95.0 cargo build --locked --release
install -m 755 target/release/drover /your/bin/drover
drover --version
```

Local candidate archives contain `drover`, its documentation, Apache license, dependency license texts and a manifest. Compare the archive against `SHA256SUMS`, unpack into a new directory, then install that binary. Check the manifest's target matches your host. The candidate is ready for owner review; public publication requires the owner's provenance sign-off.

## Set up Herdr and open Drover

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

The hub keeps a small JSON-lines log at `hub.log` in its state directory (see [Hub log](diagnostics.md#hub-log)); `drover doctor` tells you if it cannot be written, and the hub runs fine without it.

## First run

The browser opens an authenticated loopback UI. Repeating `drover open` reuses this selected hub. See [browser login and startup](startup.md) for SSH access, the browser-opening fallback, manual token recovery, session cookies and the security rules the hub enforces.

1. Create a project and workstream.
2. Enter the absolute checkout, choose the installed CLI, and launch. Complete a startup trust dialog only for a checkout you trust.
3. Ask the agent to report status and to use `drover_ask_question` with a choice and `wait_seconds: 1`. Let its turn finish.
4. Answer in the browser. The answer is saved first; the verified idle conversation is then prompted to retrieve it.

See [launch, adopt and questions](launch-and-adopt.md) for what the answer states mean. **Open pane** handles native requests outside the matrix's verified controls.

## Check MCP prerequisites

Check a launched local run's MCP prerequisites with the socket and run ID from this hub:

```sh
drover doctor --cli claude --socket /short/private/drover-state/hub.sock --run run_EXAMPLE
```

- Doctor checks stdio catalog and hub-socket prerequisites independently.
- With `--run` it requires a running verified launched run and records the last-known run-scoped MCP report timestamp.
- A failed launch or a run that has never reported receives an unverified-connection remedy.
- Even a prior report does not prove that the CLI remains attached now; ask the agent to report status to confirm current communication.
- Doctor does not invoke agent tools or acknowledge answers.
- A missing run, disconnected socket or absent integration receives a named remedy.
- Use the generated per-run config. An adopted or outside-resumed Claude Code session gets Drover's tools from the [standing entry](launch-and-adopt.md#adopted-cleared-and-resumed-sessions). If you `/clear` or start a new conversation in a Claude Code pane Drover owns, the cleared run is archived and the new conversation continues as a new adopted run in the same pane ([details](run-controls.md#a-cleared-conversation-is-adopted-in-place)).

## Other setups

- **A Linux execution host with a macOS hub**: follow [managed hosts](spoke.md#set-up-a-host).
- **An isolated Herdr session for a demo**: see [Herdr sessions](startup.md#herdr-sessions).
- **Archiving finished runs**: see [archive, restore and delete](archive-and-delete.md).
- **Recovery, maps and artifacts**: see [recovery](recovery-and-release.md), [maps and documents](maps-and-documents.md) and [artifacts](artifacts.md).
