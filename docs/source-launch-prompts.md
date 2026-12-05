# Map launch prompts

A map launch keeps three inputs separate: required map/ticket instructions, effective workflow or saved launch instructions, and an optional one-time owner task. The confirmation shows the complete initial task sent to the pane. Editing any source launch field invalidates the confirmation. A changed source or workflow also fails server revalidation before a new claim.

Selecting a workflow fills its effective instructions. Editing them selects a one-time replacement automatically; clearing them intentionally supplies an empty override. Switching workflows keeps an explicit replacement and the owner task. Choosing “Use workflow instructions” resets the instructions field to the selected template/default. None of these edits saves the workflow.

An empty owner task leaves the required context in place. The existing task/instructions size and whitespace validation still applies. Unknown launch or delivery results are reconciled by the existing request ID, never automatically submitted again.

Run/claim/map/ticket identifiers are bootstrap metadata in the generated run-scoped MCP configuration and its initialize instructions. They are validated against that MCP run and never prepended to the confirmed pane task at delivery. Local Claude, Codex and OpenCode configurations and the existing remote Claude configuration carry the same context. This proves configuration/protocol behavior; it does not claim that an upstream client/model has consumed or acted on those instructions. The identifiers grant no additional tool authority.
