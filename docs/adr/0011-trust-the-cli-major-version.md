# Trust a CLI's major version, not an exact version

Status: accepted. Owner decision, 2026-12-20 (markview review of the owner proofs and the needs-owner list). Reverses the exact-version rule that shipped with Exit and that [ADR 0005](0005-exit-may-close-the-pane-after-a-verified-exit.md) relied on.

Drover enabled native Exit (and Codex Interrupt) only for the exact CLI versions in `VERIFIED_CLIENTS`, and added a version only after the owner ran `tests/acceptance/local.mjs` on it. The agent CLIs update every few days, so the table was always behind and the owner saw a warning on nearly every run: the gate produced noise, not safety. The owner's words: "it shouldn't care on minor build number", "just assume it works for the major version. stop gating this on stupid things. these agents update frequently, and all i get are warnings", and the version gate "should be lifted everywhere, esp on launch configs too".

## Decision

- A client is trusted when its CLI and MCP client name match a table entry **and its major version equals the entry's major**. Minor, patch and a `-`/`+` build tail pass. A version is a plain number of at least major.minor (no leading zeros, no trailing dot) with at most one such tail and nothing else; trailing text such as `2.1.351abc` or `2.1.351 extra` is not a version. Codex's `0.x` versions all have major 0, so all of them pass, as the owner asked.
- A different major version, a version that is not a number, or a different client name is still untrusted. The disabled reason names the version the CLI reported and the major Drover trusts.
- The rule applies to every "is this version allowed at all" decision: the MCP client check, the process proof, Exit, the measured Interrupts, native resume admission and recognising Claude Code's `versions/<version>` executable. Launch configuration, settings and source launches had no version gate. One was added for #77: a launch is refused for an OpenCode older than major 2, because Drover's v2 TUI adapter cannot run on it ([diagnostics](../diagnostics.md)). Newer versions are not gated.
- The table keeps the exact measured version as a note for the docs.
- The owner's acceptance run is no longer a precondition for a new minor version.

## What does not change

- The process proof still binds the run's pane, terminal, conversation, PID, executable image and foreground group. An unproven process, a remote host, an unmeasured operating system or an adopted conversation still gets no control.
- The proof records the version the CLI actually reported, tail included, and the checks that compare a run's identity between preview and action compare that exact text. A CLI that changes version in between is refused.
- Interrupt is enabled only for the CLIs it was measured on ([Measured capability cells](../run-controls.md#measured-capability-cells)).

## Consequences

- An upstream minor release that changes the native `/exit` or Escape behaviour would be trusted without a check. The owner accepted that risk; the idle-agent check, the verified-absence rule and the saved intent before input still bound what a wrong guess can do (an `/exit` typed to an idle agent that does not understand it is not confirmed and nothing is resent).
- A new major version is untrusted until a row is added.
