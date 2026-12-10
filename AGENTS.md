# Drover

Drover tracks a developer’s coding-agent work and the results it produces. It is a Rust hub/spoke tracker for Claude Code, Codex and OpenCode runs.

## Git history

Keep `main` linear. Land work by rebase or cherry-pick so history is a straight line; never create merge commits. When fanning out to worktree branches, cherry-pick each branch's commits onto `main` in order.

## Agent skills

### Issue tracker

Issues and maps live in local Markdown under `.scratch/`. See `docs/agents/issue-tracker.md`.

### Triage labels

Use the five default triage labels. See `docs/agents/triage-labels.md`.

### Domain docs

Drover uses a single domain context. See `docs/agents/domain.md`.
