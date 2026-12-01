# Work the next ticket

Reusable prompt: paste it into a fresh agent session to build the next unblocked Drover ticket.

```text
Work the next unblocked Drover build ticket.

1. Read AGENTS.md, GLOSSARY.md, docs/agents/issue-tracker.md, .scratch/drover-v1/spec.md,
   and .scratch/drover-v1/map.md.

2. Find the ticket. Scan .scratch/drover-v1/issues/ for files with `Type: build` and
   `Status: open`. A ticket is unblocked when every ticket in its `Blocked by:` line is
   `Status: resolved`. Take the lowest number.
   - If no `Type: build` tickets exist, or all are resolved but spec.md's
     "Implementation sequence" has remaining work, first write the remaining slices as
     ticket files (numbered after the highest existing number, `Type: build`, `Status: open`,
     `Blocked by:` the previous slice, one demo-able outcome and explicit scope limits each).
     Slice 01 (see a local Herdr session in Drover) is already built, so record it as a
     resolved ticket pointing at its commit. Then continue with the first open one.
   - If nothing is unblocked, say what blocks the lowest open ticket and stop.

3. Claim it: set `Status: claimed` and save before doing any work.

4. Inspect the repo, then read the resolved Wayfinder decisions and research the ticket
   links to. Use the glossary terms. Stay inside the ticket's scope. Use original code,
   public references, and synthetic fixtures only.

5. Work on a branch named `slice-<NN>-<slug>`, started from the latest slice branch (or main
   if there is none). Do not commit to main, and do not push or merge.

6. Implement it. Run `cargo fmt`, `cargo clippy --all-targets`, and `cargo test`. Verify the
   demo end to end in a real browser, and against a real Herdr session when one can run
   locally. Say plainly what you could not verify. Do not claim anything you did not run.

7. Commit the slice, ending the message with the attribution line given in the session
   reminder. Then append `## Answer` to the ticket (what was built, commit, verification
   results, remaining gaps), set `Status: resolved`, and add a pointer under Decisions so far
   in map.md. If you hit a decision that belongs to me, stop and ask instead of guessing.

8. Report what passed, any gaps, the exact commands to reproduce the demo, and the next
   unblocked ticket.
```

Notes:

- `Type: build` is an addition to the tracker's ticket types (`research`, `prototype`, `grilling`, `task`).
- `.scratch/` is gitignored, so ticket and map updates stay local.
