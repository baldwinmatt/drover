# Connection observations and recovery

The connection strip shows the outermost known problem: browser connection, hub availability, execution host, then an observed stopped agent. Browser or hub loss cannot establish that a host or agent stopped. A fetch network error while the browser reports online cannot locate the fault; the strip states that uncertainty. A timeout or HTTP 5xx indicates hub unavailability as observed by the browser, without claiming that the hub process ended.

## Recovering a connection

Use Retry now to read the current state again, or wait for automatic retry. For browser connection loss, check the network. For hub unavailability, use the existing hub startup method described in [Startup](startup.md). An expired sign-in returns to login.

During browser/hub loss, changing controls are disabled with a reason, including keyboard submissions, launch, answers, trust/dismiss, settings, conversation controls and auto-close Keep open / Close now. No changes are queued. Last-known views, navigation, filters, history and drafts remain available while the page stays open. One page-level stale-since line marks the retained view.

A complete successful page read restores access. Reconnect reads existing launch requests, continuation receipts, control records and deletion targets. It never resends launch, input, answer wake or conversation controls. The reconnect notice gives the unconfirmed-action count and states that nothing was resent. A connection-owned blocking error clears after recovery; uncertainty and business errors remain available for inspection.

An unknown outcome must be checked before another action. Only an existing settled not-sent result exposes an explicit retry of its frozen confirmation. Each nonjournaled write gets a distinct client attempt identity. Only metadata is retained for the tab in session storage before I/O, so a write whose reply is still in flight is counted as unconfirmed. A known response settles only that attempt. Transport loss, an indeterminate HTTP failure or an unreadable accepted reply retains the unknown outcome; a definitive refusal stays a refusal. These attempts are never replayed. An accepted request receipt stays settled if its older reply later fails. A deletion target verified absent stays reconciled; absence does not prove how the earlier request was delivered. Backend control delivery can remain unknown after its accepted receipt is found. Deletion uncertainty clears only when complete overview records or an exact run lookup establish that the target is absent. A target still present does not establish that the original deletion was not sent; that uncertain deletion has no retry action.

Saved map decisions have a read-only Check decision outcome. A fresh submission first records only its frozen source identity, revision and answer hashes in the hub, then durably admits the source write once. The answer text stays in the browser recovery record and its intended tracker files. Checking reads existing source markers and receipts; it never completes a missing map pointer or repeats a partially written decision. Only a prepared request proven not sent, with the same current source context, exposes the named retry. Confirmed receipts clear recovery without a POST. Partial writes and legacy requests without an authoritative receipt remain unknown and require inspection/manual recovery in the original tracker. Source-writing decision POSTs require a prior prepared receipt; an unprepared legacy POST cannot establish not-sent status or write source files. Pending source writes block project deletion and ticket-number reuse; project deletion removes the scoped receipt metadata.

Host recovery opens the host page with its last observation and existing target-bound trust/dismiss controls. An observed stopped run points to the separately verified Resume / Launch again options. Unsupported CLI/host combinations stay disabled. Browser and hub failures never become attention items; host warnings retain the behavior in [ADR 0001](adr/0001-priority-orders-the-attention-queue.md).

## Understanding observation times

The strip's last-updated time is the browser's completed page read. Host details separately show the spoke's last-seen time, or when this browser received a successful local Herdr read. Each verified native run detail snapshot supplies its own observation time, independent of the agent-report time. Use Re-check run observation for a new read. Reconnect refreshes the selected detail without resending an action.

Unknown/no-pane runs and changed occupants supply no new verified run timestamp. Compact cursor records omit per-request observation clocks, so unchanged pagination retries stay stable. Native presence or absence does not establish agent readiness. Resume's process-bound presence can remain readiness unknown, and none of these reads clears native approvals or saved questions.

Times are relative, with exact UTC timestamps on hover. The last-alive time in stopped-agent guidance comes only from verified presence observed in the current browser; unavailable history says not observed. Outages retain the browser's last successful observations.

Host and pane responses are sampled separately. The header uses a newly known outer failure even if a host row briefly retains an older connected observation until another read.

## Verification scope and current limits

The focused suite is `cd tests/browser && node connections.test.mjs`; `npm test` in that directory runs the complete browser chain. Rust checks use `cargo fmt --check`, `cargo clippy --all-targets -j2 -- -D warnings`, `cargo build --locked -j2` and `cargo test -j2 -- --test-threads=2`.

The browser suites exercise synthetic native observations, offline/5xx/auth failures, independent timestamps, retained drafts, read-only navigation, keyboard/API mutation blocking, auto-close controls, uncertainty and no resend. A separate demonstration used actual upstream Herdr, production Drover and Chrome with an explicitly owned empty workspace: real host stop/restart, browser loss, retained drafts and an actually accepted local record write whose reply was lost. It did not establish native conversation, Resume/Exit, remote-host or general CLI capability parity, and sent no model work or pane input.

The focused `node connection-outcomes.test.mjs` suite exercises actually accepted local record writes with lost or unreadable replies, separate uncertain attempts, in-flight counting, known refusal, never-sent validation and read-only failures. Generic write errors use structured outcome classification: an ambiguous attempted write says Outcome unknown and directs a read/reconciliation; no error wording is used to infer whether the write was sent.
