# Agent runs coordinate through the hub

Status: accepted (decided with the owner 2026-12-27, GitHub issue #6).

Two runs acted on one pull request and the owner relayed between them by hand. The second run did not know to ask, so messaging alone would not have helped: a run first needs to see who else is on a branch or PR.

## Decision

**Who is working on what**

- Evidence is what runs told Drover: an explicit claim, a push report, or a PR artifact report. A PR's observed head branch makes the PR and the branch one target while it is open. A merged or closed PR counts as nobody's work, as does what was said about its head branch before it ended (issue #54). Working directories and panes are not used: runs sit in home folders or work in worktrees.
- The server instructions tell a run to claim when it starts on a branch or PR and before it pushes, reruns checks, merges or changes auto-merge, and to ask the owner before acting on one another run is on.
- Claims are advisory and block nothing; a run holds at most 20. Claiming records and returns the other live runs in one step, so two runs cannot both see nobody. A claim ends when the run releases it, exits or is archived.
- Any tracked run may look up any target across projects and hosts. It learns who the other runs are, their state, evidence and last status report, never prompts, questions or pane contents.
- An empty answer means no live run has reported the target, and says so.

**Messages**

- Any live tracked run may message any other. No broadcast, and nothing to exited or archived runs.
- Messages use the owner-prompt delivery path with an agent origin, carry no owner authority, and are visible to the owner, who may drop them while queued.
- Owner prompts go ahead of queued agent input, which has its own cap of 3 queued per recipient.
- Uncertain delivery is shown, never resent, and blocks the queue and raises Needs you as an uncertain owner prompt does, because the text may be in the pane.

**Waits**

- First kinds: another run finished, a deadline, and a PR's required checks settling on its current head, or the PR merging or closing. A PR wait is refused when Drover cannot observe the PR or it has no required checks.
- Waits are one-shot, survive a hub restart, wake exactly once, raise nothing in Needs you, and always have a deadline (default 24 hours, at most 7 days).

**Limits**

- 10 messages an hour between two runs (both directions together), 30 a day from one run, 8 KB each, 5 open waits per run. An owner prompt to either run resets the pair's hourly count. Refusals are visible.

**Surface and hosts**

- MCP tools `drover_work`, `drover_send_message`, `drover_wait` and `drover_cancel_wait`. No general discovery or search.
- The hub alone owns claims, messages and waits. Spoke runs send requests through the outbox and read the reply on a later sync; no reply means "unknown, hub unreachable", never "nobody". An unanswered `drover_work`, `drover_send_message`, `drover_wait` or `drover_cancel_wait` request is withdrawn rather than applied late, when it would be stale and its caller could not hear a refusal; a message can be sent again under the same request ID. This is additive (ADR 0002).

## Slices

Each ships on its own: (1) who is working on a branch or PR, local runs asking; (2) the same for spoke runs; (3) agent messages; (4) waits on a run or a deadline; (5) waits on PR checks, merge and close.

## Considered options

- **Infer the branch from the run's working directory.** Rejected: it is wrong for worktrees and runs started outside a checkout.
- **Lock a branch to one run.** Rejected: Drover cannot stop a `git push` or `gh` command, so a lock would promise what it cannot keep.
- **Claude Code hooks that block the command.** Rejected for now: the server instructions ask first.
