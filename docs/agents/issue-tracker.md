# Issue Tracker · Local Markdown

Issues and specs for this repo live as markdown files in `.scratch/`.

Drover 0.1.0 and 0.1.1 have landed; `Cargo.toml` is at 0.1.1, and their planning trees are `.scratch/drover-v1/` and `.scratch/drover-v1.1/` (finished history, not active). `.scratch/` is Git-ignored, so it exists only in a local checkout that has the planning tree; it is not part of a public clone.

Active efforts are `.scratch/drover-fast-follows/` (the follow-up release after 0.1.1; spec accepted 2026-12-06), `.scratch/agent-coordination/` and `.scratch/xdg-layout/`, each with a `map.md`. Goal tickets (`.scratch/<effort>/goal.md`, for example `repo-hygiene`) record newly raised work awaiting triage.

## Conventions

- One feature per directory: `.scratch/<feature-slug>/`
- The spec is `.scratch/<feature-slug>/spec.md`
- Implementation issues are one file per ticket at `.scratch/<feature-slug>/issues/<NN>-<slug>.md`, numbered from `01`, never a single combined tickets file
- Triage state is recorded as a `Status:` line near the top of each issue file (see `triage-labels.md` for the role strings)
- Comments and conversation history append to the bottom of the file under a `## Comments` heading

## When a skill says "publish to the issue tracker"

Create a new file under `.scratch/<feature-slug>/` (creating the directory if needed).

## When a skill says "fetch the relevant ticket"

Read the file at the referenced path. The user will normally pass the path or the issue number directly.

## Wayfinding operations

Used by `/wayfinder`. The **map** is a file with one **child** file per ticket.

- **Map**: `.scratch/<effort>/map.md` (the Notes / Decisions-so-far / Fog body).
- **Child ticket**: `.scratch/<effort>/issues/NN-<slug>.md`, numbered from `01`, with the question in the body. A `Type:` line records the ticket type (`research`/`prototype`/`grilling`/`task`); a `Status:` line records `open`, `claimed`, or `resolved`.
- **Blocking**: a `Blocked by: NN, NN` line near the top. A ticket is unblocked when every file it lists is `resolved`.
- **Frontier**: scan `.scratch/<effort>/issues/` for files that are open, unblocked, and unclaimed; first by number wins.
- **Claim**: set `Status: claimed` and save before any work.
- **Resolve**: append the answer under an `## Answer` heading, set `Status: resolved`, then append a context pointer (gist + link) to the map's Decisions-so-far in `map.md`.
