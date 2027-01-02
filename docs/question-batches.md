# Structured question batches — historical implementation checkpoint log

This is a **historical implementation log**, not the current release status.
Source, uncompiled and unrun labels below describe their named checkpoint revisions;
later evidence does not retroactively change those observations. The authoritative
current status lives in the [ticket](../.scratch/drover-v1.1/issues/31-answer-a-batch-of-structured-questions-together.md),
[commander progress](../.scratch/drover-v1.1/commander-progress.json) and
revision-bound evidence (moved out of the repository to `~/Archive/drover-scratch/drover-v1.1/evidence/31-question-batches/` on the owner's machine, so it is not a repo path and not in a public clone).
A newly changed HEAD is unverified until its own fresh checks are recorded there.

## Historical source refresh notes

Checkpoint status when recorded: **UNCOMPILED; RUNTIME UNVERIFIED**.
The current composition is staged on provisional diagnostics predecessor
`069fd3a552e672519d6678a24b6f2e8a8b7f1e2f`; integration and review belong to the commander.
The source refresh retains build identity/favicon/header, corrected phone wrapping
and 390px/320px identity checks, and the predecessor's invalid-remote validation and single
request-start diagnostics target snapshot, including both mutation regressions.
Refresh to the final reviewed predecessor is required before runtime verification
and review if that candidate changes.
Only static formatting, JavaScript syntax, suite inventory and preservation checks
have run after this refresh. The earlier bounded compile at
`c305b4388b418355283346ddac969ce118da2b08`, based on `9d5ad27`, is historical
and does not verify the current composition. No Rust tests, browser suite,
native batch demo or independent ticket 31 review has run on this composition. Fresh compiler/build
checks, full runtime verification and review remain required.

A later successful verification belongs to the earlier provisional source
`ca3591d1c08d50c3a29854340f00d84dd8023b60` on rejected predecessor `31be525`:
fmt, strict locked/offline all-target Clippy, build, focused batch/Resume privacy/
retirement checks, and the original full Rust command passed (394 tests, zero
failures, two existing ignored). This is historical evidence for that exact pin;
no compiler, test, browser or native check ran after the current source refresh.
Its regular binary SHA256 was
`4009068f8a50f7500aa3f5b8ab728691d285c6dd370f753c17a97cc16e4ddf4d`
with compiled identity `v0.1.0 · ca3591d · clean build`. It is not the current
source's binary. Browser and native batch demonstrations remain unrun at that historical pin.

At `8ee880b`, fresh compiler/focused Rust gates and the full Rust command passed
(394 tests, zero failures, two existing ignored). The focused synthetic batch
browser fixture passed. The original full37 browser run failed in review-polish's
cross-workstream origin-draft assertion after twelve passing commands. Controlled
read-only probes reproduced an inherited acceptance race: automatic recovery
removed the pending record without clearing its origin draft, leaving a later
manual handler without that origin. The original full-run timeline was not
recovered; a later extra status-read constraint failure in the controlled probe
remains a separate limitation. Original errors and probe evidence are preserved.

The current source adds one accepted-workflow settlement helper for automatic,
manual and successful direct paths. It reads the current matching pending intent,
clears only its origin draft before removal, and settles the exact accepted ID.
Late handlers with no pending intent preserve newer drafts. A deterministic
review-polish case holds the original accepted POST response and a manual GET,
runs automatic GET-only settlement, checks original-origin clearing and unrelated
target retention, then enters a new origin draft and releases both late handlers.
It asserts one launch POST, stable accepted identity and new/unrelated drafts
surviving both late replies and refresh. All original assertions and run counts
remain unchanged. This fix and regression have only static checks; no current
compiler, Rust, browser or native verification has run. A new clean commit changes
compiled build identity and requires fresh verification.

At the later `ead86ab` checkpoint, the focused original-plus-new review-polish
regression and focused batch browser fixture passed, as did fresh compiler gates
and all394 Rust tests. The uninterrupted full37 browser run reached continuation
cleanup after its feature-pass report, then failed with ENOTEMPTY on its owned
root; the fixture already awaited Hub exit. A controlled actual Hub→fake-Herdr→
trusted append-helper gate reproduced logger survival after parent-only stop,
recreation of calls and ENOTEMPTY. The original failed run's writer/timeline was
not captured and remains unknown. The one-shot probe proved owned PID/group
absence before exact success cleanup; original evidence stays unchanged.

The current source changes only synthetic continuation-fixture lifecycle: a
hardwired fake-Herdr helper starts a private Hub session/group, records immutable
PID/UID/birth with PGID and transition history, validates a fresh live leader and
members before one scoped SIGTERM, reaps the Hub and waits for every observed
PID/group to disappear before removal. Unknown/reused ownership or a bounded
teardown failure preserves files and its error. Native/live modes cannot use this
helper. Existing assertions and product deadlines are unchanged; no production
Herdr/process code or rm retries were added. The new helper and an actual-helper
blocked-logger regression are source/static only, awaiting explicit review/grant
before any private-group signal or runtime verification. `ead86ab` binaries are
historical host-probe inputs, never current final acceptance evidence.

Original base: `6874fb28d6125f3862555914b6dc881f8c5e90b0`.
Rebased source pin: `3adb97223aa7b1dadff0c75af42cc2d8e54651fb`;
branch `v11-slice-31`. The original checkpoint `86a21a6` was successively
rebased through `7a8940d` and `42ac1a8`. The current rebased implementation,
deletion integration, compile correction and Resume privacy commits are
`b4d8bfd`, `68160c1`, `afcc3e0` and `8e2e3b8`. A later bounded compile caught and
corrected the pending-Resume fixture's new optional continuation fields. Runtime
gates remain pending.
Authoritative scope: accepted v1.1 implementation spec revision 2, Structured
question batches / default 7, and ticket 31. All new examples are synthetic.

## Implementation

The existing question rows retain the pending/saved/delivered lifecycle, wake
outcome and run identity. Optional `batch_id`, `recommendation`, `note` and
`shared_note` fields deserialize to `None` for old state and single-question
clients. Batch questions must be answered through the version-bound batch path.

`StateData.question_batches` stores the originating run, immutable agent request
ID/input, question IDs, current owner version, and accepted submission receipts.
A receipt stores its original reviewed version, answers, individual notes and
shared note. Exact retries return current state. Changed payloads under the same
request ID and stale owner versions fail. All submitted answers are validated
before one store save; rollback restores memory on failed persistence. Unanswered
rows remain waiting. A later subset has its own shared note and cannot replace
previously accepted notes or answers. Ledger events still contain IDs, not bodies.

The run-scoped MCP tools are `drover_ask_question_batch` and
`drover_get_question_batch`. Submission requires a stable `request_id` and 1–20
`questions` with `text`, optional `choices`, and optional `recommendation`.
Retrieval uses the returned `batch_id` and returns the exact question/answer/note
fields for that run. Delivery is acknowledged through the existing per-question
ack operation only after the MCP result is written to stdout. Single-question
retrieval also includes its complete serialized question, so a batch wake can
use the existing question retrieval path without losing notes.

Remote batches extend the existing durable outbox with one `question_batch`
event, written atomically with its local questions and batch. Existing answer
sync/receipts now carry batch ID and notes per accepted answer. Replay does not
replace saved answers. Remote batch creation events validate run/host/instance,
immutable input and IDs, active parent and unarchived run. Individual answer
receipts can arrive across bounded sync pages; no separate delivery queue exists.
Remote question batch events must fit half the existing 256 KiB sync page.

The grouped owner form offers Take recommended, overrides, unanswered fields,
individual notes and a shared note. Recommendations only prefill explicit values.

Choices are suggestions, for single questions and batches: the owner may type any
other answer up to the answer length limit, so a reader of an answer must not
assume it is one of them. A recommendation must still be one of the choices.
Tab-scoped session storage retains drafts and exact pending submission payloads
across reload. Refresh retains focus/caret/scroll through existing render logic.
An owner must explicitly review a newer batch version before submitting an older
draft. A lost response retains the exact payload for a read-only outcome check. Full
owner question snapshots include the authoritative batch submission receipts.
An exact accepted receipt clears the private pending payload and terminally settles
its request, so a late POST failure cannot recreate uncertainty. An absent receipt
only permits an explicit same-ID retry after the POST has stopped being in flight
and the reviewed batch version is unchanged. A stale version requires owner review;
unknown or incomplete reads never permit replay. The attention queue
shows one grouped item per pending batch using the workstream priority rule.
Native approvals are unchanged.

## Withdrawing

A run can withdraw its own question (`question_id`) or batch (`batch_id`) with
`drover_withdraw_question`. Waiting questions become **Withdrawn by the agent**:
they leave Needs you, keep their text, refuse later answers and are never woken.
They no longer hold up auto-close or deletion.

An answered question is not withdrawn. Its saved answer and notes are returned by
the call and delivered like any retrieved answer, so in a partly answered batch
only the rest are withdrawn. A batch that loses a question advances its version,
so an older draft must be reviewed again. Repeating a withdrawal is safe.

For a spoke run the hub decides, because only it knows every saved answer. While
the hub is unreachable the call fails and says so; nothing is queued.

## Integration seams

Deletion ticket 18 and Settings ticket 22 are integrated at the new source pin.
The deletion transaction now removes `question_batches` by scoped `run_id` along
with ordinary questions, including every private accepted-submission receipt.
Deletion previews count batches, submissions and scoped remote answer receipts;
the preview revision binds all those records and receipt content. Existing
per-question remote transport receipts are purged by exact final question ID,
without dropping other runs' receipts. Preview responses and ledger events do
not expose question, answer or note bodies.

Remote capability retirement now purges local batch data with its question rows
and existing outbox entries, and the durable mutation guard rejects retired-run
batch records. Existing hub delayed-event retirement checks run before batch
handling. Browser refresh prunes drafts and exact pending request payloads when
an authoritative question fetch no longer includes the batch. Authored tests
cover run/workstream/project deletion, private receipt binding, retained other
scope data, restart, delayed submissions, and remote retirement. None have run.

The current rebase preserves integrated Settings state/defaults, ticket 19's
control/uncertainty/target guards, ticket 20's native continuations and identity-only
continuation receipts, ticket 23's browser startup behavior, and all existing
browser test entries. The same pending-Resume privacy guard in `Hub::handle` now
covers both `AskQuestionBatch` (including idempotent retries returning old notes)
and `GetQuestionBatch`. Batch wakes and result delivery already reuse the guarded
`WaitAnswer`/`AckDelivery` operations. Owner batch saves remain owner operations;
the remote capability allowlist refuses `AnswerQuestionBatch`, as it refuses
existing owner question operations.

New, unexecuted composition regressions model Launching and Unknown Resume states
with a provisional wrong-conversation identity. Exact ask retries, new asks,
batch retrieval, per-question retrieval and delivery acknowledgments must all
return a sanitized refusal without changing any prior question, answer, note or
batch receipt. Additional unexecuted regressions cover remote owner-save spoofing
and delayed batch replay after deletion even if an event receipt already exists.

Partial batches deliberately remain ordinary pending Question rows so pending
question archive/exit/auto-close guards apply, including ticket 19's retained
exited questions. Ticket 27's optional typed completion outcome/identity handling
is now integrated. The rebase preserves the original sender timestamp and
identity, omission of absent optional outcome on legacy wire payloads, and the
existing canonical-hash/accepted-receipt replay regression. A static source
comparison checked that the status event construction/application and that
regression are unchanged from the reviewed pin; no runtime claim follows from
this check. Batch guidance was appended to the typed-completion agent guidance,
and every auto-close browser script entry was retained. Batch input has no
dependency on configurable runtime defaults. The commander owns final rebases, reviews,
tracker resolution and fast forward integration; no publication is authorized.

## Connection and recovery composition

Batch saves use the existing global browser/hub mutation barrier, including direct
submission calls. Offline edits remain drafts; no save is queued. Private batch
payloads stay in tab-scoped draft storage, while the global unconfirmed count uses
only request identities and deduplicates the matching client attempt. Check
submission outcome is read-only. Refresh reconciles exact accepted receipts and
missing submissions without a POST; it never completes answers, notes or wakes.
Settled missing requests retain their frozen payload for an explicit retry.
Accepted receipts are terminal; malformed or conflicting receipts stay unknown.
The questions and batch metadata in the owner GET are captured under one store
lock. An incomplete response without batch metadata cannot prune private intent
or enable retry. Verified batch deletion prunes its private draft and pending ID.

The authored browser regression now includes an actually accepted held POST,
authoritative GET confirmation, late reply loss and no duplicate POST; it also
covers failed-before-forwarding, exact pending count without client metadata,
incomplete reads and an explicit same-ID retry only after a complete missing
receipt read. These new checks have **not run**.

## Verification recorded so far

Historical bounded compile at `c305b4388b418355283346ddac969ce118da2b08`
(2026-12-04): `cargo fmt --check` passed (0.47 s),
`cargo clippy --locked --offline --all-targets -j2 -- -D warnings` passed (21.45 s),
and `cargo build --locked --offline -j2` passed (25.94 s). No fixes were needed.
Cargo 1.95.0 and rustc 1.95.0 used a new task-private target and Cargo home with
only the existing public crates.io registry copied; no global cache/configuration
or credential files were changed. The manifest and exact logs are retained at
`/private/tmp/d31-compile-u9i929m_/manifest.json` and its sibling `logs/` directory.
The 50,792,840-byte binary SHA256 is
`86cfbd1b8343eabdf9c515e3089ca60e6bff1f466eb592e81bd38ac9699ad9f9`.
These compiler gates compile authored tests but do not execute them.

Historical preparation below belongs to earlier checkpoints, not the current
runtime verification:

Passed lightweight checks only, repeated after the pinned rebase and deletion
seam edits. A static comparison also confirmed that integrated Rust function
names and every browser package test entry were retained:

```sh
cargo fmt --check
node --check tests/browser/question-batches.test.mjs
node -e "const fs=require('fs');const parts='head.html styles.css body.html script-api.js script-state.js script-rail.js script-detail.js script-prompts.js script-batch.js script-maps.js script-settings.js script-render.js script-data.js script-events.js foot.html'.split(' ');new Function(parts.map(f=>fs.readFileSync('src/ui/'+f,'utf8')).join('').match(/<script>([\s\S]*)<\/script>/)[1]);"
git diff --check
```

Note: the page is assembled from the parts in `src/ui/`, joined in the order of `INDEX_PARTS` in `src/http.rs`; the command above checks the assembled script.

Preliminary bounded compile attempt on `2726ed0007acdd1c376d8f1c8f3a16067c512951`:

```sh
cargo clippy --all-targets -j2 -- -D warnings
# exit 101
```

Compiler diagnostics were all in the authored end-to-end test: E0425 for
unqualified `Value` at lines 7796, 7803 and 7839, and E0599 for `.iter()` on the
JSON value returned by `questions()` at line 7847. Source now qualifies
`serde_json::Value` and obtains its array before iterating. No Cargo rerun was
performed after the correction because the compile-only slot was released for
ticket 19's quiet verification. That original JSON type/iteration correction was subsequently compiled cleanly
in the bounded follow-up below; no runtime test has executed it.

Bounded follow-up on `31d7b246529401f31b0edc5966ee6d800fa56a0f` plus the
source-only fixture correction committed with these notes (2026-12-04):

- `cargo fmt --check`: exit 0.
- `cargo clippy --all-targets -j2 -- -D warnings`: initially exit 101 with E0063
  in the authored pending-Resume fixture. Ticket 27 added `confirmed_ms`,
  `previous_completion_identity` and `previous_completion_outcome` to
  `continuation::Attempt`; the synthetic pending fixture now sets them to `None`.
- The same strict all-target Clippy command after the correction: exit 0, 7.06 s.
- `cargo build --locked -j2`: exit 0, 28.06 s.
- No source changed after these passing compiler/build gates; only these
  verification notes were updated. No Rust tests, Chrome or native actions ran.

Local compiler/build logs:

```text
/private/tmp/drover31-clippy-31d7b24.log
/private/tmp/drover31-clippy-completion-fixture.log
/private/tmp/drover31-build-completion-fixture.log
```

These preliminary gates do not cover the eventual final integration rebase.

Pending after the commander assigns the quiet runtime verification slot,
and repeat compiler/build gates after any final integration rebase:

```sh
cargo clippy --all-targets -- -D warnings
cargo build
cargo test -- --test-threads=1
node tests/browser/question-batches.test.mjs
DROVER_REAL_HERDR=1 node tests/browser/question-batches.test.mjs
```

Use the worktree's normal `target` directory for the browser script's binary.
Install/use the existing browser dependencies without modifying the lock file;
the script uses `puppeteer-core` and an installed Chrome. The real mode starts
and stops a uniquely named isolated Herdr server/workspace, launches real Claude
through Drover, and sends **synthetic batch calls** through the run's real MCP
bridge. This is real Herdr/Claude launch and browser/MCP delivery evidence only,
not evidence that the Claude model chose to emit the batch. Remote reconnect
coverage is currently an authored in-process durable spoke/hub test; it is not a
real SSH or Linux spoke demonstration. Existing local/remote uncertain-wake tests
must remain passing; no new live uncertain-wake claim exists at this checkpoint.

Authored checks (not executed): state atomic subset/invalid subset/storage rollback,
exact ask/answer retry and changed-payload refusal, reviewed version binding,
bounds/recommendations/legacy state, pending archive guard, ledger privacy;
remote outbox restart/reconnect/replay/capability scope and notes/receipts;
MCP + HTTP partial save/delivery; Chrome grouping/recommendation/override/notes,
refresh focus/reload drafts, partial save/unanswered state, exact receipt replay,
hub restart, saved/delivered retrieval and later subset note preservation.

The browser test was added to the existing browser suite. Full suite execution
has not run. Resolve compiler/test failures, rerun the required checks, then
replace this checkpoint status with exact source revision, commands, observed
results and any remaining live platform gaps before requesting review.
