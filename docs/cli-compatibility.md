# Verified CLI compatibility

The matrix below was verified on December 2, 2026 and is NOT re-verified for the December 5, 2026 candidate `d6ae13067c1be14803a7b2c9ee84b9f3f7e0ee77`: real-CLI acceptance has not been run there and the SSH mixed-host run was waived by the owner (no SSH target; not run). Doctor on the development macOS host currently sees Claude Code 2.1.337 and Codex 0.173.0, newer than the versions in the table. This is the local release-candidate matrix for Drover 0.1.0, tested December 2, 2026 against candidate `89edb794df68987cdc3272a2bf46c3abcede6d5b`. An owner provenance sign-off was recorded for that candidate only; `main` is later and its real-CLI and SSH results are not re-verified (see the [acceptance report](release-acceptance.md)). Public publication has not happened. The release version is 0.1.0. Install Herdr and upstream CLIs separately; install each CLI's current Herdr integration on its execution host before launching. Without that integration Herdr can recognize a ready screen while lacking native conversation identity; Drover retains the answer and safely withholds wake.

| Host topology / native target | Verified environment | Actual upstream owner loop |
| --- | --- | --- |
| macOS single host, `aarch64-apple-darwin` | macOS 27.0.1 (26A434); Rust 1.95.0; Herdr 0.9.5; Chrome 158.0.8127.89; Node 22.13.1 | Claude Code 2.1.334, Codex 0.172.0, OpenCode 2.4.2: launch, status, artifact, question, browser answer, native session capture, state-only hub restart and delayed wake/retrieval |
| macOS hub / native Linux spoke, `aarch64-unknown-linux-gnu` | Linux 6.12.5-linuxkit / glibc 2.36 native ARM64 container over real SSH; Rust 1.95.0; Herdr 0.9.5; Claude Code 2.1.334 | Actual Claude map dispatch and document flow, real remote MCP question/browser answer; delayed answer after live wait, verified conversation wake and answer retrieval |
| Native Linux single host, `aarch64-unknown-linux-gnu` | Same independently installed Linux dependencies; hub on Linux, owner Chrome through SSH loopback forwarding | Acceptance fixture runs the actual map/document owner loop and delayed wake on Linux |

The installed macOS Herdr integrations are Claude v11, Codex v10 and OpenCode v13. The native Linux Claude integration is v11. No upstream credential files were copied between hosts or users. Linux build/tests use a separate unprivileged UID for POSIX permission-failure fixtures; actual authenticated Claude remains under its existing Linux account. Builds are native ARM64; these results do not verify x86_64, Windows or emulated binaries.

## Launch and control modes

| CLI mode | Per-run MCP | Native approval controls | Conversation fork / explicit resume |
| --- | --- | --- | --- |
| Claude interactive TUI through Herdr | Generated `--mcp-config`, appended guidance; only Drover tools pre-approved | Local startup trust-folder dialog: fresh exact directory/two-option menu and run identity required for Trust folder/Exit. Other requests and remote startup trust use **Open pane** | Not advertised |
| Codex interactive TUI through Herdr | Invocation-local `-c mcp_servers.drover.*`, 3700-second timeout, approval for this server only | **Open pane** | Not advertised |
| OpenCode v2 interactive TUI through Herdr | Per-tab `OPENCODE_CONFIG_CONTENT`, private `--standalone` server, `mcp.servers.drover`, legacy protocol/direct tools; Drover tools alone allowed | **Open pane** | Not advertised |

Remote launches currently support Claude Code. Adoption supports local running Claude panes and verifies terminal/conversation continuity; adopted panes have no newly installed Drover MCP bridge. App Server, ACP, shared OpenCode server/HTTP permission control and cross-host resume are outside this verified matrix. No allow/deny claim is made for a request Drover cannot individually address. Linux local startup trust controls follow the same parser and identity checks; the actual fixture can use Open pane fallback when needed.

A live MCP wait defaults to 300 seconds and is capped at 3600; the Codex/OpenCode client timeout exceeds that cap. Ending or cancelling a wait leaves the question durable. Wake requires the pinned native conversation, Herdr session, terminal, CLI and a fresh idle/done observation. Drover persists one wake intent before input and never automatically repeats an uncertain attempt. A wake submission alone does not clear the question; an MCP answer result confirms delivery. Pane reuse, missing identity, a busy agent and host outages retain the saved answer.

## Acceptance coverage and limits

The Chrome suites in `tests/browser` (19 on `main`; nine at the candidate) and Rust integration tests cover all adapter configuration paths, supported native trust choices, stale/mismatched request refusal, uncertain input/restart, adoption, immutable workflow overrides, priority/age queue gating, map source/claim/decision authority, document open-comment guidance, inaccessible documents, artifact detach/re-report and durable PR handoff acknowledgments. The remote lost-launch test disconnects after possible acceptance, keeps the ticket claim and reconciles after restart with no duplicate launch. History tests verify metadata collisions, bounded pages and immutable-prefix append behavior on both native targets.

The actual local fixture additionally restarts each live CLI run from a directory containing only `state.json`, verifies the same run/session/pane references and attachments, reconstructs the pending question and delivers an answer after the wait ended. A separate ledger-only fixture contains only the surviving ledger and recovers project/workstream context from published references. Actual remote map/document acceptance uses an authenticated upstream Claude conversation from an owner-pretrusted synthetic checkout rather than a synthetic MCP bridge. The committed fixture stops on an unaddressable approval and sends no approval keys. The public GitHub observation check reports an existing public PR into synthetic local context, forwards only live GET responses, verifies one shared artifact, and preserves handoff acknowledgment and PR state through refresh/restart. It creates no PR or repository and establishes no private-repository or protected-check permission coverage.

See [reproducible checks and opt-in real fixtures](recovery-and-release.md) and the [quickstart](quickstart.md). The source build uses pinned Rust 1.95.0 and Cargo.lock; the local packager records exact commit/target/toolchain, SHA256 hashes and upstream legal texts. The final candidate's acceptance report records its immutable archive checksums and owner-review status. Successful automated tests do not supply owner provenance sign-off.

Public interface references: [Herdr integrations](https://herdr.dev/docs/integrations/), [Claude MCP](https://code.claude.com/docs/en/mcp), [Codex MCP](https://learn.chatgpt.com/docs/extend/mcp?surface=cli), [OpenCode MCP](https://opencode.ai/docs/mcp-servers/).

Herdr requires an available shell for agent startup. A foreground command in
a shell startup file can make Herdr refuse the launch before it starts the
agent. Drover records that refusal as a failed launch.
