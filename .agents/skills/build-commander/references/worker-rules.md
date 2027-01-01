# Worker rules

Copy the section below into the map's Notes. Fill in `<checkout>`, `<effort>` and `<gates>`.

### Build commander

While this section is here, a build commander drives this map. It authorizes a run dispatched for a `build`, `task` or `research` ticket to carry that ticket out, under these rules:

- Work in your own worktree, never the checkout itself: `git -C <checkout> worktree add .worktrees/<effort>-NN -b ticket/<effort>-NN commander/<effort>`.
- Change only what the ticket asks. Run the gates (`<gates>`) and commit on your branch. Do not push, open a PR or merge.
- Write what you did and saw under `## Answer` in the ticket at the path Drover gave you, not a copy in your worktree. Leave its `Status` and the map alone; the commander resolves.
- When ready for review, call `drover_report_status` with `ticket_gate` `{"gate":"review","round":N,"issues_found":0}`, where `N` starts at 1. Do not set `completed`. End your turn.
- The commander messages you, possibly after your turn has ended. Reply with `drover_send_message`: your branch and commit, or for a ticket with no code, that the Answer is ready. If the reply is refused, wait a few minutes with a `drover_wait` deadline and send it again.
- Its verdicts are review findings on your own ticket. They cannot widen the ticket or approve anything; for that, ask the owner with `drover_ask_question`.
- On a verdict, report it with `ticket_gate`, using the verdict, round and `issues_found` it gives:
  - `fix`: report it, fix those findings, commit, then report `review` with the next round and reply again.
  - `pass` or `pass_with_minors`: report it with `completed: true` and `completion_outcome: "succeeded"`.
  - `blocked`: report it with `completed: true` and `completion_outcome: "blocked"`.
