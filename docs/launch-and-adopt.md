# Launch, adopt and questions

## Launch

Launch: in the UI, enter an absolute working directory on a workstream, select the installed CLI and press **Launch agent**. Each launch has isolated MCP settings; shared CLI and checkout configuration are not edited.

## Adopt

Adopt: in the live panes table, pick a workstream and press **Adopt** on a pane Herdr reports as `claude`. Drover records the pane's terminal and agent session. A run's **Verification** column says whether the live pane still matches; only a verified run offers **Focus pane**, and the hub re-verifies before acting. A reused, replaced or vanished pane is refused, and adopting a pane that is already tracked is refused with an error naming its run; it does not open that run.

## Questions

Questions: a launched run gets its own MCP server (`drover mcp`, configured for its CLI at launch) with `drover_report_status` (with an optional `completion_outcome` argument, see [Auto-close](auto-close.md)), `drover_ask_question`, `drover_ask_question_batch`, `drover_get_question_batch`, `drover_get_answer`, `drover_report_artifact` and `drover_report_push` (the artifact and push tools are described in [Artifacts](artifacts.md); the batch tools in [Question batches](question-batches.md)). A question shows under **Agent questions** as *Waiting for owner*; answering saves it (*Answer saved*) and completes the agent's live wait, and *Delivered* appears once the tool result went out. If the wait ended first, Drover prompts the verified idle instance of the recorded conversation to retrieve the saved answer by question ID. A submitted wake is not delivery confirmation. Missing session identity, reused panes, active agents and outages leave the answer saved. The durable wake outcome prevents automatic repeat input after an uncertain reply or restart. Adopted panes have no MCP server.

## Trust dialog

Trust dialog: if Claude Code asks to trust a new working directory, the run stays `launching` as **Waiting for owner** and offers **Trust folder** / **Exit** only for the verified two-option dialog. The hub rechecks the pane and exact request, reads the current selection, persists the decision and sends the required selection keys. Unknown or changed dialogs fall back to **Open pane**. A repeated decision cannot send input twice. Drover sees the dialog close and moves the run to `running`, or to `unknown` if Claude Code left the pane.
