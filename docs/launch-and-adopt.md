# Launch, adopt and questions

## Launch

Launch: in the UI, enter an absolute working directory on a workstream, select the installed CLI and press **Launch agent**. Each launch has isolated MCP settings; shared CLI and checkout configuration are not edited.

## Adopt

Adopt: in the live panes table, pick a workstream and press **Adopt** on a pane Herdr reports as `claude`. Drover records the pane's terminal and agent session.

- A run's **Verification** column says whether the live pane still matches. Only a verified run offers **Focus pane**, and the hub re-verifies before acting.
- A reused, vanished or different-conversation pane is refused. Adopting a pane that is already tracked is refused with an error naming its run; it does not open that run.
- One exception to "a different conversation is refused": if the owner clears the conversation (`/clear` or a new conversation) in an adopted or launched Claude Code pane that keeps its terminal and CLI, Drover [adopts the new conversation in place](run-controls.md#a-cleared-conversation-is-adopted-in-place).
- Adopting by hand a pane whose older run was cleared does the same replacement as the background poll: the older run is archived and the new conversation becomes the run, in the older run's workstream and kind, whichever workstream was picked.

## Questions

A launched run gets its own MCP server (`drover mcp`, configured for its CLI at launch). After `/clear` it acts for the [run that replaced it](run-controls.md#a-cleared-conversation-is-adopted-in-place).

### Adopted, cleared and resumed sessions

A Claude Code session that Drover did not configure gets the same tools from a standing entry. Add it once, on the machine that runs the hub:

```sh
drover doctor --fix
```

This runs `claude mcp add --scope user drover -- <drover> mcp --standing --socket <hub.sock>` and adds `mcp__drover` to `permissions.allow` in your Claude Code `settings.json`. If the hub uses `--state-dir` or `--socket`, pass the same to doctor.

- Sessions already running have no tools until you restart or resume them (`claude --resume <conversation>`).
- A session has the tools only while Drover tracks its pane. Adopting a pane announces them to the running session within a few seconds.
- They act on the run that holds the pane's conversation now, so a `/clear` moves them to the new run.
- A resumed conversation whose run was shown exited is reopened; see [Conversation controls](run-controls.md#an-exited-conversation-resumed-outside-drover-is-reopened).
- Claude Code only, on the hub's machine. Remote hosts, Codex and OpenCode are not covered.

To remove it: `claude mcp remove --scope user drover`, and delete the permission rule.

How a question is answered:

1. The question shows under **Agent questions** as *Waiting for owner*.
2. Answering saves it (*Answer saved*) and completes the agent's live wait. *Delivered* appears once the tool result went out.
3. If the wait ended first, Drover prompts the verified idle instance of the recorded conversation to retrieve the saved answer by question ID.

A submitted wake is not delivery confirmation: **Delivered** means the MCP answer result was written. Missing session identity, reused panes, active agents and outages leave the answer saved. The durable wake outcome prevents automatic repeat input after an uncertain reply or restart.

### For agents: the MCP tools

| Tool | Use | Details |
| --- | --- | --- |
| `drover_report_status` | Report progress and completion; optional `completion_outcome` | [Auto-close](auto-close.md) |
| `drover_ask_question` | Ask the owner one question | above |
| `drover_ask_question_batch`, `drover_get_question_batch` | Ask several structured questions and read the answers | [Question batches](question-batches.md) |
| `drover_get_answer` | Retrieve a saved answer by question ID | above |
| `drover_withdraw_question` | Withdraw a question or batch the run no longer needs answered | [Withdrawing](question-batches.md#withdrawing) |
| `drover_report_artifact`, `drover_report_push` | Report documents, PRs, links and pushes | [Artifacts](artifacts.md) |

## Trust dialog

Trust dialog: if Claude Code asks to trust a new working directory, the run stays `launching` as **Waiting for owner** and offers **Trust folder** / **Exit** only for the verified two-option dialog. The hub rechecks the pane and exact request, reads the current selection, persists the decision and sends the required selection keys. Unknown or changed dialogs fall back to **Open pane**. Claude Code asks **Trust this repository?** instead when the directory is a subdirectory of a repository or a linked worktree; yes would trust the whole repository, so Drover only waits and you answer in the pane. Buttons are offered for local runs only; a remote run is answered in the pane. A path too long for one line gets no buttons, because the wrap can hide a space. A repeated decision cannot send input twice. Drover sees the dialog close and moves the run to `running`, or to `unknown` if Claude Code left the pane.
