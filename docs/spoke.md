# Managed execution hosts

This page is the one place for setting up, upgrading and diagnosing a managed execution host (a host running a Drover spoke), with every default named. The sections after [Diagnostics](#diagnostics) describe behavior and contracts.

## Defaults

| Setting | Default | Override |
| --- | --- | --- |
| Spoke state directory (spoke ID, operation journal, outbox, private MCP state, `answer-conflicts.jsonl`) | `$HOME/.drover/spoke` on the execution host | `drover spoke --state-dir` |
| Spoke socket | `<spoke state dir>/spoke.sock` | `drover spoke --socket`. The hub's relay looks in `$HOME/.drover/spoke/spoke.sock` unless told otherwise, so a custom spoke `--state-dir` or `--socket` needs a matching hub `--spoke-socket` |
| Herdr instance on the execution host | the host's normal instance (the spoke passes session `default`) | `drover spoke --herdr-session <name>` (a named session never falls back to the normal one) |
| Herdr executable (spoke) | `herdr` | `drover spoke --herdr-bin` |
| SSH executable (hub) | `ssh` | hub `--ssh-bin` |
| Remote Drover executable (hub) | `drover` on the remote `PATH` | hub `--remote-drover` |
| SSH options the hub adds | Normal hub link: `-T`, `BatchMode=yes`, `ConnectTimeout=8`, `ServerAliveInterval=5`, `ServerAliveCountMax=2`; no host-key options, so host-key checking comes from your SSH config. Doctor and Diagnostics probes also add `StrictHostKeyChecking=yes` and `UpdateHostKeys=no` | your `~/.ssh/config` |
| Hub state directory | `./drover-data` | `--state-dir` |
| Hub web UI | `127.0.0.1:7878`, loopback only | `--listen` |
| Cargo version | `0.1.0`; builds are told apart by the build label | none |

Use a private state directory for each spoke. The state directory and the socket's directory must be on a filesystem that supports `flock` and hard links to sockets; local disks do, while NFSv3 without a lock manager and some FUSE mounts do not. On such a mount the spoke refuses to start with an error naming the requirement; use a local `--state-dir` and, for the hub, a matching `--spoke-socket`.

## Set up a host

1. On the execution host, install Drover (build it from the same source as the hub; see [quickstart](quickstart.md)), Herdr and Claude Code. Sign in to Claude Code there; account credentials stay on that host.
2. Install the Herdr integration on the host: `herdr integration install claude`, then start the host's normal Herdr instance with `herdr`.
3. In another terminal on the host, check it with `drover doctor --cli claude --checkout /absolute/checkout`, then run `drover spoke` (add `--state-dir` or `--herdr-session <name>` only to override a default above). For an isolated demo use `herdr --session <name> server` and `drover spoke --herdr-session <name>`.
4. On the hub machine, configure noninteractive SSH (the hub link uses `BatchMode`). The hub does not force host-key checking on its normal link, so add the host key to `known_hosts` yourself and set `StrictHostKeyChecking` in `~/.ssh/config`; doctor probes are always strict. Then check the route with `drover doctor --cli claude --host user@linux-box` and start the hub with `--host linux=user@linux-box`. The hub runs `ssh <target> drover relay`. Add `--remote-drover` or `--spoke-socket` only if the remote binary or socket is not at its default.
5. The hub pins the first spoke ID it sees. A different spoke ID is refused until you verify the replacement and press **Trust the new spoke** on the host.

## Upgrade a host

Installs are owner-run. The hub never pushes binaries, installs software or restarts spokes; it only reports the spoke's build label and any version skew. To upgrade:

1. Build the new Drover from the same source as the hub, then install it with the owner-run script, which uses your own SSH config and `known_hosts` unchanged (it adds no host-key options): `python3 tools/upgrade-spoke.py user@linux-box target/release/drover [--remote-path PATH] [--ssh-bin ssh] [--ssh-option OPT]`. It checks that the binary runs, uploads it beside the target, confirms the host reports the same build label, then renames it into place, keeping the old binary as `<path>.prev`. The default install path is `.local/bin/drover` under the host's home; use `--remote-path` to match the hub's `--remote-drover` or the host's `PATH`. It prints the old and new build labels, does nothing if the host already reports the same label (safe to rerun), and on any failure leaves the installed binary untouched. It never touches the spoke state directory and never restarts the spoke. Copying the binary yourself (for example with `scp`) also works.
2. Restart the spoke on that host: stop the running `drover spoke` and start it again with the same options. If startup reports `Unleased socket at ...`, remove that exact socket path and retry; this can be a one-time cleanup on upgrade (see [recovery](recovery-and-release.md)). The spoke ID and journal live in the state directory and survive a restart. The hub reconnects and replays pending reports and answers.
3. Run `drover doctor --cli claude --host user@linux-box` from the hub machine and confirm the spoke's build label matches the hub's `drover --version`.

Upgrade the hub and every spoke together. The handshake compares only the protocol number (currently 5), so an older spoke on the same protocol that lacks a newer operation is not caught at connect time. The hub reports `spoke_unsupported` when it sends an operation the spoke does not recognize (see Diagnostics); other mismatches may surface as ordinary errors.

## Diagnostics

- `drover --version` shows the build label: Cargo version, short git hash and a clean or dirty marker. `drover doctor` and the version-skew error show it too.
- `drover doctor --cli claude --host user@linux-box [--spoke-socket PATH] [--remote-drover PATH]` checks SSH and the spoke protocol without saving a binding. The hub's **Settings, Diagnostics** page runs the same checks for a configured host; see [host diagnostics](diagnostics.md).
- `spoke_unsupported` means the spoke answered `bad_request` with `unknown variant` for the exact operation the hub sent, so it does not recognize that operation. Other same-protocol mismatches, such as a changed field, may surface as ordinary errors instead. The error names the operation, the spoke's build label and its capabilities; upgrade Drover on the spoke host as above.
- A protocol mismatch is refused at the handshake with a message naming both versions; upgrade the older side.
- `<state dir>/answer-conflicts.jsonl` on the spoke records answers that differed from the one already saved (details below). The hub shows nothing for it; read it over SSH.
- A host outage keeps last-known state and disables host-dependent controls. A launch whose reply was lost stays **Unknown**; inspect the pane before acting.

Proof labels: unit and browser tests use **synthetic** fixtures (fake `ssh`). The setup, upgrade and defaults on this page are **source-checked** only; no live host was used. Real SSH acceptance was recorded on 2 December for an earlier candidate (`89edb79`); for the 0.1.0 candidate the mixed-host SSH run was waived by the owner and not run (see [release acceptance](release-acceptance.md)). A live mixed-host check of these steps is an owner-run proof.

## Behavior and contracts

The hub runs `ssh <target> drover relay`. SSH host-key checking remains enabled through the owner's SSH configuration. The protocol version (currently 5) and persistent spoke ID are checked before control; a hub and spoke on different versions are refused at the handshake with a message naming both versions, and the older side must be upgraded. Protocol 5 added the Herdr target to the spoke's Hello. Protocol 5 also includes the `Authentication`, `Diagnostics` and `RetireAgents` requests and the `SourceOperation::InspectDecision` source request (sent when the hub inspects a recorded decision's original source). The `ReadMap` reply also carries the ticket fields `has_answer`, `review_before_close` and `content_hash`, and the reply's `decision` markers. There is no separate version for any of these, so every protocol 5 spoke in this release handles them. A run also retains its original Herdr session and spoke ID. Rebinding a logical host never grants an older run control of a replacement spoke.

Hello also carries two additive fields, `build` (the build label: Cargo version, short git hash and a clean or dirty marker, shown by `drover --version`, `drover doctor` and the version-skew error) and `capabilities` (a list of feature names). Both are optional and ignored by peers that do not know them, so they do not change PROTOCOL: a hub treats a spoke without `build` as an unknown build, and an older hub reads the same Hello fields it always did.

Additive changes never bump PROTOCOL, and no compatibility floor binds until a usable 0.1.1 is public; see [ADR 0002](adr/0002-additive-changes-do-not-bump-the-spoke-protocol.md). When the hub sends an operation an older spoke cannot deserialize, the spoke answers `bad_request` (unknown variant) and the hub reports `spoke_unsupported`, naming the operation, the spoke's build label and its capabilities; upgrade Drover on the spoke host.

The host view shows reachability, last observation and affected runs. Each outage has one warning, placed after prioritized items. Dismissal names the displayed outage and survives hub/browser restart until reconnection. A stale dismissal cannot dismiss a later outage. **Trust the new spoke** names the displayed replacement ID, then checks a fresh connection before saving that exact binding. A different next responder is refused.

Remote launches prepare a run-scoped capability and MCP config on the execution host. The capability permits only that run's status, question, retrieval, and delivery operations; it cannot perform owner actions or read another run's question. Configurations and `agent-state.json` have mode 0600. Reports and questions are saved in a durable outbox before acknowledgment. The hub imports stable event IDs atomically with state, so lost replay acknowledgments do not duplicate a question. Unknown-run events remain queued for recovery without blocking other runs. Saved owner answers return to the spoke, complete a live wait or remain retrievable by question ID. Delivery is recorded only after the stdio bridge writes the answer result. An ended wait may receive one verified-idle wake for the recorded conversation; uncertain input is not automatically repeated.

When the hub sends a different answer for a question the spoke has already saved, the spoke keeps the first answer, receipts the replay as usual and appends one record to `answer-conflicts.jsonl` in the state directory (mode 0600). Each line is JSON with `run_id`, `question_id`, `answered_ms` (when the first answer was saved) and `conflict_ms` (when the differing answer arrived); it never contains answer text. A question gets at most one record, an identical replay writes none, and the file keeps the newest 100 records. The hub shows nothing for this; read the file over SSH. A failure to write it is logged and does not block the sync batch.

Replay uses bounded pages of at most 32 events and 256 KiB, rather than sending the entire history. The hub durably retires saved answers only after an execution-host receipt, and checkpoints event cursors so an invalid retained event cannot starve later reports. Every answer and acknowledgment batch retains the exact spoke and Herdr session selected before transmission; rebinding cannot send an older batch to the replacement. Each socket carries its own verified handshake identity, independent of concurrent host-status observations.

Launch and initial workflow-prompt operations have durable request IDs. A lost reply is uncertain, not a reason to retry automatically. Reconciliation requires a successful recorded start and matching conversation evidence; a manually appearing Claude process in the created terminal is insufficient. A startup trust dialog or missing conversation identity can therefore remain **Unknown** after a lost acknowledgment. Inspect the pane before acting. Native Trust/Exit controls and pane adoption remain local; remote startup dialogs offer **Open pane** only while their identity is verified.

Verification uses synthetic fixtures plus a macOS hub and native ARM64 Linux container over actual generated-key SSH. Herdr 0.9.5 and Claude Code 2.1.334 were installed independently. The isolated remote CLI reaches its real trust dialog without copying account state. Protocol/browser tests can use the exact run-scoped stdio bridge to exercise offline reporting, questions, answers and replay without claiming that an authenticated Claude conversation produced those messages. Authenticated remote CLI acceptance is a separate recorded verification result.

The [version 1 owner run-summary/detail API](run-api.md) is hub-local. It adds no spoke request of its own: the spoke protocol stays at version 5 (including `Authentication`, `Diagnostics`, `RetireAgents` and `SourceOperation::InspectDecision`). The scoped MCP/outbox/sync/answer contracts are additive within protocol 5, not unchanged: `RemotePayload::QuestionBatch`; `completion_outcome` on `RemotePayload::Status`; `batch_id`, `note` and `shared_note` on `RemoteAnswer`; `ask_question_batch` and `get_question_batch` in the spoke agent allowlist; the MCP tool catalog gains `drover_ask_question_batch` and `drover_get_question_batch`; the `PrepareRun` registration equality check also compares `source_request_id` and `source_preview`; and the `ReadMap` reply adds the ticket fields `has_answer`, `review_before_close` and `content_hash` and a `decision` field. The handshake compares only the protocol number, so an older protocol 5 spoke or hub cannot handle these additions and the handshake does not detect it; upgrade both sides together. Remote runs receive the same compact owner summaries and on-demand details through the hub.
