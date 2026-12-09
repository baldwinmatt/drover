# Exit may close the pane after a verified Exit

Drover has never closed a pane. [Run controls](../run-controls.md) told the owner to close the pane in Herdr to remove the process, and the UI said "Archive never exits panes". This ADR reverses that for one case: the native **Exit** action may close the run's Herdr pane, only after the exit is verified, and then archive the run.

Decided with the owner on 2026-12-09. The sequence follows the owner's work Drover: confirm, send the CLI's own exit, wait up to 30 seconds, close the pane, archive.

## Decision

- **Sequence.** The owner confirms (the dialog names the steps). Drover sends the CLI's own exit. A verified exit is a fresh observation of the agent's absence, the existing proof. Only then does Drover close the pane, and then archive the run.
- **No verified exit, no pane close.** If 30 seconds pass without one, nothing further happens: the pane stays open, the run stays live and the run view says "Exit not confirmed". The Exit request is never resent.
- **Same proofs.** Exit uses the existing process, version, idle and target checks. Remote hosts, unmeasured operating systems and unverified processes keep their disabled reason and the pane link. There is no new way to stop a process.
- **Archived runs.** Exit is enabled for an archived run, including one archived unverified whose process may still be live. After a verified exit its pane closes, it stays archived, and its unverified mark is removed. Interrupt stays refused for archived runs.
- **Pane close is journaled and never retried.** The attempt is saved before the call (`pane_close_attempted`), then `pane_closed` or `pane_close_failed`. If the close fails or its result is unknown, the run stays closed, the run view says "Pane still open: close it in Herdr", and Drover does not retry, automatically or by button. A pane that now holds a different terminal is never closed. A pane already gone counts as closed.
- **Closed means closed.** After a verified exit the run sits in the rail's Finished group, never enters the attention queue as a Finished item, and any pending auto-close grace is cancelled.
- **Archive respects its blockers.** Open questions, pending approvals, uncertain input, unsettled controls and the other archive refusals still apply. A blocked run is left exited and un-archived with the reason named. There is no "archive anyway" from Exit. A failed pane close also leaves the run un-archived, because Archive needs the terminal gone.
- **Only Exit closes a pane.** Archive, Archive unverified and deletion still change Drover's records only.

## Considered options

- **Archive regardless of blockers.** Rejected: it can orphan open questions, approvals and claimed tickets.
- **Retry a failed pane close.** Rejected: closing a pane is destructive and its failure may be uncertain.
- **Refuse Exit while a blocker exists.** Rejected: the exit itself is safe; only the archive waits.

## Consequences

- `herdr pane close` is the first pane-level destructive call Drover issues. Workspace rollback already used `tab close`.
- [Run controls](../run-controls.md), [auto-close](../auto-close.md) and the [quickstart](../quickstart.md) describe the new behaviour.
