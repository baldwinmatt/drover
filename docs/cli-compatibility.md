# Local CLI integration modes

Slice 21 uses the CLI's interactive terminal through Herdr. Install the desired CLI separately and sign in before launching. Select it on the workstream page. Adoption remains Claude Code only. Conversation forks, same-run resumes and remote MCP setup are not advertised by this slice.

| CLI | Per-run MCP setup | Native requests in this mode |
| --- | --- | --- |
| Claude Code | A generated `--mcp-config`, appended Drover guidance and approval of Drover's tools only | The startup trust-folder menu is handled when its directory, two options and selection can be read and its run/pane still match. Trust folder and Exit target that freshly checked request. Other native approvals use Open pane. |
| Codex | Invocation-local `-c mcp_servers.drover.*` overrides, including a 3700-second tool timeout and automatic approval for this server only | Open pane. Drover does not claim ownership of App Server requests from a separate interactive TUI client. |
| OpenCode v2 | A per-tab `OPENCODE_CONFIG_CONTENT` overlay, private `--standalone` server, `mcp.servers.drover`, legacy MCP protocol and direct tools; Drover tools alone are allowed | Open pane. This adapter does not connect to an arbitrary shared server or reply to its experimental HTTP permission requests. |

Drover's default live wait is 300 seconds, capped at 3600. Codex and OpenCode tool timeouts are set above that cap; a client cancellation still ends the live wait without consuming the answer. Answers remain retrievable by question ID.

A session ID is captured at launch when available, or when the launched process first reports through its run-scoped MCP bridge. Codex and OpenCode may create it only on the first turn. A recorded ID is never replaced. Wake-up requires that ID, the recorded Herdr server session, terminal and CLI, and a fresh idle/done observation. Drover saves the wake intent before submitting one new turn; an uncertain submission is preserved and never automatically retried. Only an MCP answer result confirms delivery. Native trust decisions use the same persist-before-input rule and a request ID derived from the run, terminal and observed menu. The parser requires the exact displayed directory and the full adjacent two-option menu; an unknown selected or numbered option, an extra row between the known choices, a path-prefix collision, a stale request or a reused terminal receives no input. Input outcomes are monotonic: a late send acknowledgment cannot erase an observed result, and a result opposed to the owner’s choice is marked Conflicted. Failed initial intent saves roll back so no skipped input is remembered as attempted. On restart, interrupted native Sending or Submitted attempts become Delivery unknown, remain in Needs you and retain their request ID for duplicate suppression. Stale trust controls are not re-enabled.

The daemon socket remains user-private (0600). Run scoping uses the run ID in the per-run bridge; it is not isolation from other processes owned by the same OS user.

## Verification

On macOS, the installed versions used for the local real-browser demo are Herdr 0.9.5, Claude Code 2.1.334, Codex 0.172.0 and OpenCode 2.4.2. All three passed a real Chrome launch/status/question/answer flow, including answering after the one-second live wait ended, waking the same idle session, retrieving the answer and reporting it back. Claude also passed real browser Trust folder and Exit choices in separate new directories. The synthetic Rust and Chrome tests cover all three adapters, MCP status and answer flow, explicit native selection, stale request/pane refusal, native fallback, first-turn session binding, and no duplicate wake after an uncertain reply and restart.

Run the automated checks with:

```sh
cargo fmt --check
cargo clippy --all-targets
cargo test
cargo build
npm ci --prefix tests/browser
npm test --prefix tests/browser
```

For a real demo, start a new named Herdr test server and a workspace, then point a Drover hub at it. Launch the selected CLI from the browser. Ask the agent to report status and call `drover_ask_question` with `wait_seconds: 1`, then end its turn if no answer has arrived. Answer after that wait ends. Confirm that a verified idle session is prompted to call `drover_get_answer`, the question becomes Delivered and a subsequent status report reflects the answer. For Claude, use a new untrusted directory to exercise Trust folder and a separate new directory for Exit. Stop only the test server and hub you created.

Linux and macOS-hub/Linux-spoke acceptance, remote MCP, App Server/HTTP/ACP permission modes and conversation forks still require the release matrix. These local tests do not establish support for those modes.

Configuration references: [Codex MCP](https://learn.chatgpt.com/docs/extend/mcp?surface=cli), [OpenCode MCP](https://opencode.ai/docs/mcp-servers/), [OpenCode configuration](https://opencode.ai/docs/config/). OpenCode's installed 2.4.2 executable also exposes its per-process `OPENCODE_CONFIG_CONTENT` setting; it is verified by the real launch rather than assumed from v1 flags.
