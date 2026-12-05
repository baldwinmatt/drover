---
name: wayfinder
description: Dispatch one specified map ticket through Drover, or author a map when no ticket is supplied.
---

When launched with Drover's **dispatched-worker context**, adopt its recorded claim instead of running the owner dispatch command. Read the authoritative map, exact ticket and linked decisions supplied by the bootstrap; verify the ticket's `Drover claim` equals that claim ID. Carry out only that ticket's demo and scope, verify its result, and report status/artifacts through this run's MCP tools. Ask owner questions with `drover_ask_question` and retrieve deferred answers by question ID with `drover_get_answer`. Resolve only after the requested outcome is achieved. A mismatched claim stops work with a structured question.

For an explicit `/wayfinder <map> <ticket>` (Codex: `$wayfinder <map> <ticket>`), dispatch exactly that ticket:

1. Read the two arguments as data: a registered map ID, exact title or source path, and a positive ticket number. Ask for clarification if either is ambiguous in the invocation. Use the supplied identity without selecting a frontier ticket yourself.
2. Invoke `drover wayfinder MAP TICKET` with each value as a separate argument. With a shell tool, quote values using the shell's literal quoting rules; never execute the invocation text. The command uses the running selected hub (`DROVER_STATE_DIR`, or `./drover-data`). Leave execution settings to Drover's effective defaults. A refused or unavailable default ends this invocation with its reason.
3. Report the returned run ID, state and request ID. If the response is lost, reconcile using the printed `--request-id` and the same map/ticket. An unknown launch remains pending; a new request ID is a new owner instruction. A required authentication-warning confirmation must be presented to the owner before launch.

Done when one run receipt or a clear refusal is reported. The dispatched worker owns the work and its structured questions; this invocation ends after dispatch. An explicit invocation authorizes only this one ticket.

For map creation, refinement, or an invocation without a selected ticket, follow [authoring](references/authoring.md).
