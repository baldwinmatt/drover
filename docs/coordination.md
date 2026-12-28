# Coordination between runs

Why it works this way: [ADR 0013](adr/0013-agent-runs-coordinate-through-the-hub.md).

## Who is working on a branch or pull request

An agent calls `drover_work` with a GitHub `repository`, a `branch` and/or `pull_request`, and an `intent`:

| Intent | Effect |
| --- | --- |
| `check` (default) | Reads only. |
| `claim` | Records that the run is working on it, then answers. |
| `release` | Drops the run's claims on it, then answers. Push and PR reports remain as evidence. |

The answer lists the other live runs with their id, name, project, workstream, host, agent, Herdr state (`unknown` when the pane cannot be verified), evidence with its age, and last status report. It also carries `claimed_by_you` and notes. Give `branch` and `pull_request` together when known: until Drover has observed the PR's head branch, only a call or claim naming both connects them, and the answer says so.

- **Evidence** is a claim, a push report on `refs/heads/...`, or a PR artifact report.
- **Branch and PR** are one target while the PR is open. A claim naming a branch and a PR whose observed head is different does not link them. Drover learns the head branch from its [GitHub observation](artifacts.md#read-only-github-access), which polls reported PRs every 60 seconds.
- **Live** means not exited, not archived and not failed to start, in an unarchived workstream and project. A claim is deleted when its run stops being live.
- **Claims** block nothing. A run holds at most 20.
- **Empty** means no live run has reported the target. Someone may still be on it.

The owner sees the same records: **Working on** on the run page, **Live runs** on a PR artifact, and `drover work`.

A run on a [managed host](spoke.md) asks through its execution host, and the hub answers on its next syncs. When no answer arrives within 15 seconds, the run is told the answer is unknown, never that nobody is there, and the request is withdrawn: a claim or release may then not be recorded, and the run has to ask again. The same answer is given until the hub has synced once, and always by a hub from before this relay.

A session already open when the hub is upgraded keeps its old server instructions until it is restarted.
