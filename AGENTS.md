# Drover

Drover tracks a developer’s coding-agent work and the results it produces. It is a Rust hub/spoke tracker for Claude Code, Codex and OpenCode runs.

## Git history

Keep `main` linear. Land work by rebase and fast-forward merge, or by cherry-pick, so history is a straight line; never create merge commits. When fanning out to worktree branches, rebase each branch onto `main` and fast-forward, or cherry-pick its commits in order.

## Agent skills

### Issue tracker

Issues live on GitHub; wayfinder maps live in local Markdown under `.scratch/`. See `docs/agents/issue-tracker.md`.

### Triage labels

Use the five default triage labels. See `docs/agents/triage-labels.md`.

### Domain docs

Drover uses a single domain context. See `docs/agents/domain.md`.

## Findings

Settle each finding from your work, a review or a failed test in this order:

1. **Fix it in this PR** if your change caused or exposed it, or it is in code you touched and takes about 60 lines or less.
2. **Drop it**, with a line in the PR body: style calls, refactors, and races or edge cases nobody has reproduced.
3. **File an issue** only if a user or CI has hit it, or the code shows it loses data or acts without being asked, and it does not fit this PR or needs the owner's decision. Search first. Flakes under load go as a comment on #141.

Filing nothing is normal. File at most one issue per PR; ask before filing a second.
