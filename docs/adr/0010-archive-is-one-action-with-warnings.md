# Archive is one action with acknowledged warnings

Status: proposed. Built during `archive-anything` (2026-12-19) on the goal's own rule that Archive is available on every run; the owner has not yet confirmed the claim and open-question defaults (see `needs-owner.md`, items 1 and 2). Amends [ADR 0005](0005-exit-may-close-the-pane-after-a-verified-exit.md).

Archive used to be several paths: **Archive**, **Archive anyway** for a gone run that had not reported completion, **Archive unverified** for a process Drover could not verify, and a separate refusal for open questions, approvals and uncertain input. The owner could not clear a run that no longer matched what Drover could prove.

## Decision

- **One action.** Archive on a run, workstream or project lists every reason Drover cannot prove the run finished and gone as a **warning** with a fixed code. The owner confirms the whole list in the same action. Nothing is a refusal, and there is no second path.
- **Nothing changes until confirmed.** The confirmation is the set of warning keys the owner saw; a changed count or a new warning lists again. A scope archive is atomic: every run's warnings are confirmed or nothing is archived.
- **Records only.** Archive never sends input, closes a pane, or releases, abandons or edits a map ticket. It reads host state only.
- **Open work stays recorded.** Open questions, approvals and uncertain input stay on the archived run and leave the attention queue. Restore returns them.
- **The ledger records every override** by fixed code (`run_archived_unverified`), never pane contents, prompts or question text.
- **Exit and Delete are unchanged.** Exit stays a separate action. After a verified Exit, Drover confirms only an unreported completion; a held ticket claim, open questions, approvals and uncertain input leave the run exited and un-archived with the reason shown. Delete still requires archive first and rechecks native absence.

A bulk archive of selected runs is the exception to both rules: it is not atomic, and it archives a run only if its warnings are exactly the confirmed ones, so one that has gone away is asked about again.

## Reversal: Archive no longer releases or abandons claims

Before, archiving a failed Map run retried the claim release first and refused until it was confirmed, and "Archive anyway" abandoned the claim. That edited the map as a side effect of Archive. It is reversed: a held claim is the `map_claim` warning, the claim stays on the archived run, and Archive does not touch the map. The background release sweep skips archived runs, so nothing edits the map after an Archive; Restore lets it act again.

## Considered options

- **Keep some hard blockers (claims, open questions).** Rejected for now: the goal says Archive is available on every run. Recorded in `needs-owner.md` as reversible.
- **Archive and release the claim.** Rejected: Archive must not edit the map.

## Consequences

- Persisted format: `unverified_archives` values gain `codes`; old records still load.
- Follow-ups (not done): a warning-code enum, renaming `unverified_archives`, and splitting the evidence out of `ArchiveOverrides`.
