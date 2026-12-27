# A standing MCP entry serves sessions Drover did not configure

Status: accepted (decided with the owner 2026-12-27).

A launched run gets its MCP server from arguments Drover passes at launch. An adopted pane, a cleared conversation in one, and a `claude --resume` started outside Drover have none, so they cannot report status, completion, questions, artifacts or pushes, and nothing shows that the tools are gone.

## Decision

- The owner adds one entry named `drover` to Claude Code's user configuration (`drover mcp --standing`) with `drover doctor --fix`, which also allows `mcp__drover` in the user's permissions.
- The bridge names no run. The hub resolves it on every call from the bridge's parent process and `HERDR_PANE_ID`: the parent must lead the pane's foreground process group, and the pane must hold the recorded terminal and conversation of an unexited, unarchived local Claude Code run. A CLI that only inherited the pane's environment gets nothing.
- Tools are listed only while such a run exists, and announced when the pane becomes tracked. The server's instructions are fixed at session start, so every Herdr-pane session gets the guidance, worded as conditional.
- An exited run is reopened when the poll sees its own conversation running again in its recorded pane and terminal. Exit was otherwise permanent, which left a resumed conversation with no tools and a pane that Adopt refused.

## Considered options

- **Exit and resume the session in place with a per-run config.** Rejected: it interrupts the session, acts only at adoption, and does not cover a later resume outside Drover.
- **Install the entry automatically.** Rejected: Drover does not edit shared CLI configuration without an explicit command.
- **Always list the tools and refuse calls.** Rejected: an untracked session should not be offered them.

## Consequences

- A launched run is unaffected: its `--mcp-config` entry of the same name takes precedence, and a `--strict-mcp-config` resume ignores user configuration.
- A session already running when the entry is added has no tools until it is restarted or resumed.
- A resumed launched run does not regain native Exit or Interrupt, which need the launch bridge's process proof.
- Codex, OpenCode and remote hosts are not covered.
