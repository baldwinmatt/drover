---
name: report-status
description: Report this run's status to the owner in Drover with the one-line "doing / next / blocked" convention. Use when asked to "report status", and at start, milestones, blocking and completion of a Drover-tracked run.
---

Report progress to the owner through the run-scoped MCP tool `drover_report_status`. If the tool is not available (an adopted pane, or a CLI without the Drover bridge), say so once, skip status reporting and carry on with the task; do not invent another channel.

## When to report

Report rarely, so the owner's history stays readable (a few reports per run, not one per step).

- **Start**: once, after you know the task.
- **Milestone**: when a stage finishes or the plan changes (tests green, slice committed). Not for every file or command.
- **Blocked**: as soon as you cannot go on without the owner or something outside your control.
- **Done**: once, at the end.
- Also when the owner asks you to "report status".

## The message convention

`message` is free text, so use one line the owner can scan:

`doing: ... | next: ... | blocked: ...`

- `doing:` what you are doing now, or what you have just finished.
- `next:` the next step. Say `none` when finished.
- `blocked:` the reason, or `no`.

Always write all three parts, using `next: none` and `blocked: no` when they do not apply.

Example: `doing: wrote the failing test for tab rename | next: implement rename_live_tab | blocked: no`

The tool limit is 4000 characters; keep the line to one or two sentences, well under it.

## The structured fields

When the tool accepts them, also send the same parts as `doing`, `next` and `blocked`, so the owner sees them reliably. Leave out `next` when finished and `blocked` unless you are blocked. Each report replaces all three, so report again without `blocked` once you can go on: a mid-run `blocked` puts the run in the owner's Needs you.

## Done, and `completed`

- While working, send `message` only. Do not set `completed`.
- When the task is finished, send a last report with `completed=true`. Any later progress report clears it.
- Set `completion_outcome="succeeded"` only if every required piece of work and check succeeded with no failure or blocker. Use `"blocked"` (finished but stopped by a blocker), `"failed"` or `"unknown"` otherwise. Leaving it out never makes the run eligible for auto-close.
- `completion_outcome="blocked"` means the run is finished and blocked. A run that is blocked in the middle is reported with `blocked:` in the line and `completed` unset.

## Blocked: also ask

When the owner's answer unblocks you, send the blocked report first and then call `drover_ask_question` (with `choices` when the answer is a pick; the owner may still type something else). If the wait ends first, the question stays open; fetch it later with `drover_get_answer`. Put the decision in the question, not in the status line. If the answer stops mattering, withdraw the question with `drover_withdraw_question`. If only something outside the owner's reach blocks you, report it with `blocked:` and no question.

## Never include

Never include question or answer text (they have their own tools), auth tokens or cookies, prompts, or full documents or file contents. Name a document by title or path, and report artifacts with `drover_report_artifact`. Keep secrets out of commands you quote.

## Supported CLIs

This skill only uses the MCP tools Drover already gives each launched run.

- **Claude Code**: the skill is found in `.claude/skills/report-status`, a link to this directory.
- **Codex** and **OpenCode**: the MCP tools are provided by Drover at launch (see `docs/cli-compatibility.md`). Whether either CLI loads this skill file from `.agents/skills` on its own is not verified; if it does not, the same convention applies from the Drover prompt.
- **Remote hosts**: Drover launches only Claude Code on remote hosts. Whether this skill file is present in a remote checkout is not verified; the `drover_report_status` tool itself reaches the hub through the spoke.
