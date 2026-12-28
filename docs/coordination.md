# Coordination between runs

Why it works this way: [ADR 0013](adr/0013-agent-runs-coordinate-through-the-hub.md).

## Who is working on a branch or pull request

An agent calls `drover_work` with a GitHub `repository`, a `branch` and/or `pull_request`, and an `intent`:

| Intent | Effect |
| --- | --- |
| `check` (default) | Reads only. |
| `claim` | Records that the run is working on it, then answers. |
| `release` | Drops the run's claims on it, then answers. Push and PR reports remain as evidence. |

The answer lists the other live runs with their id, name, project, workstream, host, agent, Herdr state (`unknown` when the pane cannot be verified), evidence with its age, and last status report. It also carries `claimed_by_you` and notes, which say when an asked PR is merged or closed. Give `branch` and `pull_request` together when known: until Drover has observed the PR's head branch, only a call or claim naming both connects them, and the answer says so.

- **Evidence** is a claim, a push report on `refs/heads/...`, or a PR artifact report.
- **Merged or closed** pull requests count as nobody's work: no claim, push report or PR report lists a run against one. The same goes for its head branch, up to the time GitHub gives for the merge or close; work reported on the branch after that shows again, even if it is the same run's. This applies even when another open PR shares the branch. A reopened PR brings everything back. The reports stay in the run's history, and a claim still counts towards its run's limit. A push relayed from a managed host is dated by that host's clock. A PR Drover has never read counts as before, as does the branch of one whose merge or close time it has not read.
- **Branch and PR** are one target while the PR is open. A claim naming a branch and a PR whose observed head is different does not link them. Drover learns the head branch from its [GitHub observation](artifacts.md#read-only-github-access), which polls reported PRs every 60 seconds.
- **Live** means not exited, not archived and not failed to start, in an unarchived workstream and project. A claim is deleted when its run stops being live.
- **Claims** block nothing. A run holds at most 20.
- **Empty** means no live run has reported the target. Someone may still be on it.

The owner sees the same records: **Working on** on the run page, **Live runs** on a PR artifact, and `drover work`.

A run on a [managed host](spoke.md) asks through its execution host, and the hub answers on its next syncs. When no answer arrives within 15 seconds, the run is told the answer is unknown, never that nobody is there, and the request is withdrawn: a claim or release may then not be recorded, and the run has to ask again. The same answer is given until the hub has synced once, and always by a hub from before this relay.

A session already open when the hub is upgraded keeps its old server instructions until it is restarted.

## Waits

`drover_wait` asks Drover to wake the calling run when another run finishes (reports completion, exits, is archived or deleted), when a pull request's checks settle or when a deadline passes, so it can end its turn instead of polling. Every wait has a deadline: 24 hours unless given, at most 7 days. Waiting for a run that has already finished answers at once and registers nothing. A run holds at most 5 open waits, and `drover_cancel_wait` ends one. Repeating an identical wait returns the one already open.

A run that reported completion but is itself still waiting has not finished. A completion report counts until the run reports again, so a run that reported completion and was then given more work by hand still counts as finished. A cleared target is followed into its new conversation.

A `pull_request_checks` wait fires when a required check on the current head has failed, when all of them have passed, or when the pull request is merged or closed. It is judged only on a GitHub poll made after the wait, so it takes up to about a minute. It is refused, with the reason, for a pull request Drover does not observe (report its URL with `drover_report_artifact` first), whose required checks Drover cannot read, or that requires none. A pull request that is already merged or closed answers at once. Comments, reviews and document changes cannot be waited for.

Required checks are read as for [required check attention](artifacts.md): the newest run of each required name and producer, so two workflows with a job of the same name count as one, and a ruleset's "require workflows to pass" rule is not seen. If Drover stops being able to judge the pull request after the wait is registered (detached, repository renamed, access lost, no longer any required check), the wait ends at its deadline.

A wait fires once, also across hub restarts, and types one notice into the run's pane through the [prompt queue](run-controls.md#owner-prompts), behind your own queued prompts. The notice says it comes from Drover and carries no owner authority. A notice that was certainly not typed is queued again a minute later, for up to a day. One whose delivery is uncertain is never resent: it shows as unknown and raises Needs you. You can drop a queued notice; the run is then not woken and is not told. A run that exits, is archived or has its conversation cleared loses its waits.

A waiting run raises no "Finished" item, is not auto-closed, and shows a **Waiting** chip; its run page lists what it waits on. Runs on a managed host wait through the same relay as messages.

## Messages

`drover_send_message` takes the `run_id` from `drover_work`, the text and a `request_id`. The message joins the recipient's [prompt queue](run-controls.md#owner-prompts) with an `agent` origin and is typed once the recipient is verified idle, under a header naming the sender and saying it carries no owner authority, with every line of the text quoted. Retrying a `request_id` returns the first receipt and never queues a second copy, for a day and for as long as the recipient's record of it is kept.

A send is refused, with the reason, when the recipient has exited or is archived, cannot take an owner prompt, or holds uncertain input; when 3 agent messages already wait for it; after 10 messages an hour between the two runs (an owner prompt to either starts the hour again) or 30 a day from the sender; and above 8 KB. A message whose delivery is uncertain is never resent: it shows as unknown, blocks the queue and raises Needs you until you dismiss it.

The recipient's run page shows the message and lets you drop it while queued; the sender's lists what it sent. A sender on a managed host is told "unsent" or "unknown" when the hub has not answered, and may retry with the same `request_id`.
