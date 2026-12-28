# Issue Tracker · GitHub

Issues and specs for this repo live as [GitHub issues](https://github.com/baldwinmatt/drover/issues). Use the `gh` CLI.

## Conventions

- One issue per piece of work, never a single combined tickets issue.
- Triage state is a label (see `triage-labels.md` for the role strings).
- Comments and conversation history are issue comments.

## When a skill says "publish to the issue tracker"

Create an issue with `gh issue create`.

## When a skill says "fetch the relevant ticket"

Read it with `gh issue view <number> --comments`.

## Wayfinding operations

Used by `/wayfinder`. Maps are not GitHub issues: they are local Markdown files under `.scratch/`, which is Git-ignored, so it exists only in a local checkout that has the planning tree. The **map** is a file with one **child** file per ticket.

- **Map**: `.scratch/<effort>/map.md` (the Notes / Decisions-so-far / Fog body).
- **Child ticket**: `.scratch/<effort>/issues/NN-<slug>.md`, numbered from `01`, with the question in the body. A `Type:` line records the ticket type (`research`/`prototype`/`grilling`/`task`); a `Status:` line records `open`, `claimed`, or `resolved`.
- **Blocking**: a `Blocked by: NN, NN` line near the top. A ticket is unblocked when every file it lists is `resolved`.
- **Frontier**: scan `.scratch/<effort>/issues/` for files that are open, unblocked, and unclaimed; first by number wins.
- **Claim**: set `Status: claimed` and save before any work.
- **Resolve**: append the answer under an `## Answer` heading, set `Status: resolved`, then append a context pointer (gist + link) to the map's Decisions-so-far in `map.md`.
