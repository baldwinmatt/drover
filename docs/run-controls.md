# Conversation controls

A run’s **Conversation controls** section shows the verified native method before Exit is confirmed. Interrupt stops the current turn and keeps the conversation. Exit retains the run, questions, saved answers, artifacts, history and ticket claim; it never resolves or releases a source ticket. A fresh observation of agent absence confirms exit. Ordinary summaries, details and background observations record verified natural exits too; opening Conversation controls is unnecessary. Completed runs with unsettled controls or an exited, still-claimed source remain visible with active work until reconciled. A stopped dispatched run whose source remains claimed (or cannot be checked) stays visible for owner attention.

Every action has a durable request ID bound to its action, target, terminal, conversation, CLI and current native process/version evidence. The hub saves intent before input, checks the current pane and exact target again, and sends at most once. Repeating a request retrieves its outcome. A lost reply or interrupted hub leaves an uncertain attempt and disables further input; refresh and **Check outcome** only read and reconcile. They never resend.

If the original conversation is still live, the owner can inspect it and explicitly confirm **same conversation still running**. The hub freshly verifies the same native identity before saving that observation. Original delivery remains unconfirmed and the old request cannot be resent. An observed exit keeps saved answers waiting for an explicit supported resume. Archive also refuses unsettled control attempts. If an uncertain Interrupt is followed by verified absence of the same pinned native instance, that absence durably closes reconciliation and permits cleanup; the history still says delivery is unconfirmed, and the input is never resent. Unknown or replaced identity cannot supply this evidence. A last verified native-request marker survives agent disappearance. The owner can dismiss that exited request’s record, bound to the exit observation; this sends no approval or pane input. A fresh verified idle/done observation of the continuing conversation clears an already-resolved marker. Unknown or replaced identity cannot clear it. After a confirmed native exit, a fresh same-terminal shell observation permits archive without closing the shell pane.

Exit is disabled while the conversation is working, showing a native approval or missing identity. Use the pane to interrupt an unsupported CLI. An unavailable host, changed target, replacement pane/session, unverified CLI version or unresolved prior input cannot authorize control.

## Measured capability cells

Measured on macOS, December 3, 2026, with Herdr 0.9.5. A method measured on one version does not authorize a different running process. The hub requires native MCP `initialize.clientInfo` from this Drover bridge, authenticated by the local Unix peer and OS process ancestry. It binds the observed name/version to the pinned run, target, pane, terminal, native conversation, PID, process start identity, executable, and current foreground process group. Executable identity comes from the actual mapped image (macOS VM vnode metadata or Linux `/proc/PID/exe`), including file identity and mapping address; replacing the installed pathname or execing another image cannot borrow old metadata. The reporting bridge image must match the hub image. Hub PATH `--version` output and agent tool reports cannot supply this proof.

Only the measured macOS host cell is admissible. Linux and other operating systems stay disabled even when their process metadata is available and the native version matches. Only a launched local run with an inherited pane association and an unambiguous foreground CLI group leader plus its direct Drover bridge children can pass. Adopted, remote, missing-handshake, backgrounded, replaced, proxy-backed or otherwise unverifiable runs stay disabled. Extra foreground-group processes conservatively disable admission. Proof is ephemeral; a live bridge can re-register its metadata after a hub restart, but actions are never retried. Changed target/native identity or process start identity invalidates old proof. Delayed initialization from a still-living background CLI cannot authorize its replacement.

| CLI / exact version | Measured native method | Current admission |
| --- | --- | --- |
| Claude `2.1.336 (Claude Code)` | Idle/done `/exit`; working interrupt unverified under usage limit | Exit only with the current process proof described above |
| Codex `codex-cli 0.173.0` | Working Escape; idle/done `/exit` | Normal installed MCP sandbox omitted pane context: disabled without a verified run association |
| OpenCode `opencode v2.4.2` | Standalone idle/done `/exit`; working interrupt unverified | Observed MCP backend has no controlling TTY: disabled |
| Remote Claude | No current candidate remote method/process proof | Disabled; local evidence does not authorize remote input |

Native MCP metadata observed without model work prompts: Claude `claude-code` / `2.1.336`, Codex `codex-mcp-client` / `0.173.0`, OpenCode `opencode` / `2.4.2`. Unknown names/versions stay disabled.

The local checks used isolated named Herdr sessions and separately installed upstream CLIs. Codex was observed working with its native “esc to interrupt” indicator and idle after Escape. All three local `/exit` commands returned to the same shell without closing the pane. Claude’s resumed usage-limit menu was detected as blocked; it was not answered. That test tab was closed during cleanup, and no automatic continuation was left running. No claim is made that pasting `! sleep 30` through Herdr selects a token-free shell mode.

The opt-in native browser test launches an actual Claude run through Drover into an explicitly owned Herdr session with a workspace. It requires an already trusted checkout, sends no model work prompt, waits for native initialize and current process proof, clicks Exit in Chrome and checks pending-question retention. It never answers a trust or native approval. The demo alone forwards through a real-Herdr adapter adding Claude `--strict-mcp-config`, keeping unrelated configured MCP workers out of the owned test group. Default owner launches containing extra MCP workers remain conservatively disabled; production arguments/config are unchanged. Create the isolated session/workspace, then run:

```sh
DROVER_CONTROL_LIVE_SESSION=<owned-session> \
DROVER_CONTROL_LIVE_CWD=<already-trusted-checkout> \
DROVER_EVIDENCE_DIR=/tmp/drover-controls-evidence \
node tests/browser/run-controls-live.test.mjs
```

The normal `run-controls.test.mjs` uses controlled Herdr observations with the actual hub and Chrome, plus a clearly synthetic native client in an owned PTY connected through real Drover MCP bridges. It covers busy/approval refusal, delayed confirmation without a changed overview, immutable request IDs, changed panes, lost replies, restart, explicit reconciliation, retained questions and actual Markdown map-claim preservation. It also proves PATH/tool-text mismatch refusal, missing/adopted proof refusal, and delayed-old-handshake refusal after a same-terminal foreground replacement while the old process remains alive. Synthetic evidence is separate from the measured native matrix.
