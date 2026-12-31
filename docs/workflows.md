# Workflows and the attention queue

## Launching from a workflow

Configure a project's **Execution settings** with its default execution host and the absolute checkout directory on each host. Create a workflow on that project with reusable instructions and optional CLI, model and host defaults. On a workstream, choose **Launch from workflow**, enter a task, and select **Preview launch**. The preview shows the target workstream, revision, host, checkout, CLI, model and final instructions.

Late preview responses are discarded if the draft or selection changes. You can edit the workstream, host, CLI, model and instructions before previewing again. **Confirm launch** saves a durable confirmation ID with the initial run, so a repeated request returns that same run even after a restart or template edit.

### If the browser loses the response

If the browser loses the response, it blocks another confirmation and offers **Check accepted run**; the original approved settings and prompt remain in private browser storage until the outcome is known. Each confirmation has its own storage key; another tab can update or clear only its own request, and owner views reread the shared registry when it changes. After **Check accepted run** reports no record, review that frozen payload and explicitly **Retry this confirmation**; the same ID prevents duplicate launch if the original request arrives late. A definitive refusal clears the pending confirmation and allows a new preview. **Confirm launch** also revalidates the settings; a changed workflow or project configuration requires a new preview.

## Host and model

Host choice follows launch override, workflow preference, then project default. An absent choice, missing checkout or unavailable host gives an error. The local host supports the installed CLI adapters; registered connected spokes execute Claude Code, Codex and OpenCode workflows (the latter two require `managed-codex-opencode` in the spoke’s Hello). Remote checkout validation happens on the spoke. It never silently substitutes another host.

## What a run retains

Each run retains its workflow ID and revision, effective host, checkout, CLI, model, reusable instructions, task and final combined prompt. Editing the template changes future launches. Old settings remain visible on the run after a page reload or hub restart.

The selected model must use its CLI's naming format: Claude aliases `sonnet`, `opus`, `haiku` or `claude-*`; Codex `gpt-*`, `o3*` or `o4*`; OpenCode `provider/model`. These checks catch format/family mismatches, not provider availability or credentials. Clear the model override to choose the CLI default. Switching away from a workflow's CLI requires an explicit compatible model or an explicit empty model override. Claude/Codex receive `--model`; OpenCode's TUI receives a run-specific `model` in its inline configuration, as described by the [OpenCode model documentation](https://opencode.ai/docs/models/).

## Initial prompt delivery

Herdr's safe launch-argument encoding does not accept multiline prompt arguments. Drover starts the CLI with its run-scoped MCP/model configuration, waits through any supported startup dialog, freshly verifies the idle pane, for Claude Code, Codex and OpenCode also waits until the CLI's input line is on screen (Herdr reports the Claude Code and Codex sign-in and first-run screens, and OpenCode still starting its server, as idle) and, for Codex, until it is not [reconnecting](run-controls.md#codex-reconnect), saying so on the run while it waits, then submits the exact frozen prompt through Herdr's agent input interface. The input intent is saved first. **Submitted** means Herdr admitted the input, not that the agent confirmed receipt. A failure or an interrupted in-flight submission is **Delivery unknown** and is never sent again automatically. Inspect the pane before taking further action. If the pane never becomes ready in this sense, the run reports that the prompt was not sent.

## The attention queue

**Needs you** includes only questions and native requests from `now` or `next` workstreams. It includes saved undelivered answers and uncertain native input outcomes. It sorts by kind, in three groups: what blocks an agent on the owner (waiting questions, trust dialogs and native permission requests, whatever else the row reports, and blockers an agent reports mid-run), then problems and other items, then finished agents. Each group sorts by workstream priority, then age. Workstream items inherit the workstream's priority; the project's priority does not override it. Hidden items stay available on their run, with a count beneath Needs you and in the rail. Raising or lowering a priority updates the queue and reports its size change. A grouped local-host warning is ungated and sorts after the prioritised items of its group. It includes only potentially live runs on the current named execution host, excluding confirmed failures and records from other Herdr sessions, has a hub-persisted identity and dismissal shared across browser views and hub restarts, and clears on an observed reconnect; a later observed outage warns again. Phone workstream cards sort by priority across projects and remain visible independently of desktop tree expansion. Project-priority map decisions are described in [maps and documents](maps-and-documents.md).

### Acknowledging uncertain input

After inspecting a pane, the owner can acknowledge its exact uncertain input reminder. This clears that reminder from Needs you while preserving the delivery-unknown outcome and its no-resend protection. The acknowledgement survives restart and is recorded in history. A later uncertain trust request requires a new acknowledgement.

## Verification

Run the checks in [tests](tests.md). The Chrome workflow suite covers gating/order, saved/uncertain items, hidden counts, phone context, workflow edits and immutable run settings; Rust tests additionally cover stale preview rejection, project scope, host/model errors, restart persistence and initial input recovery.
