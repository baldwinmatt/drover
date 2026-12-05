# Work the next ticket

Build the frontier ticket of type `build` on the Drover 0.1.0 map. Any agent can run this: point it at this file, or invoke the `work-next-ticket` skill, which points here. Paths are relative to the repository root.

`Type: build` extends the tracker's ticket types. A build ticket is one demo-able slice with explicit scope limits.

## Procedure

1. **Orient.** This procedure requires the local, Git-ignored `.scratch/drover-v1/` planning tree; without it, stop and ask for it. Read `AGENTS.md`, `GLOSSARY.md`, `docs/agents/issue-tracker.md`, `.scratch/drover-v1/spec.md` and `.scratch/drover-v1/map.md`. Use glossary terms in code, tickets and reports.

2. **Take the frontier.** Apply the tracker's **Frontier** operation to `Type: build` tickets, lowest number first. Branch on what you find:
   - **Frontier ticket exists:** take it.
   - **No build tickets, or all resolved, while the spec's *Implementation sequence* has unbuilt work:** write a ticket per remaining slice. Number them after the highest existing ticket. Give each `Type: build`, `Status: open`, `Blocked by:` the previous slice, one demo outcome, and explicit scope limits. Record slice 01, "See a local Herdr session in Drover", as resolved, citing commits `c4b30f5` and `b4d9cd3`. Then take the new frontier.
   - **Open tickets exist, all blocked:** report each blocker and stop.
   - **Everything built:** say so and stop.

   Done when one ticket is named, or you have stopped with the reason.

3. **Claim.** Apply the tracker's **Claim** operation before any work.

4. **Read the ticket's context.** Read the resolved Wayfinder decisions and research it links. The ticket's demo outcome and scope limits bound the work. Source material is original code, public references and synthetic fixtures.

5. **Branch.** Create `slice-<NN>-<slug>` from `main`, or from the previous slice's branch while that slice is unmerged. Commit on this branch only; the owner pushes and merges.

6. **Implement and verify.** Done when all of these hold:
   - `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` are clean.
   - The ticket's demo has run end to end in a real browser.
   - The demo has run against a real local Herdr session when `herdr` is installed.

   Every check you could not run is a named gap with its reason.

7. **Commit and resolve.** Commit the slice, ending the message with the attribution trailer your harness or the project instructions specify, if any. Apply the tracker's **Resolve** operation: the `## Answer` records what was built, the commit, verification results and remaining gaps.

8. **Report.** State what passed, the gaps, the exact commands that reproduce the demo, and the next frontier ticket.

A decision that belongs to the owner stops the work at any step: ask the owner, with a recommendation, and wait.
