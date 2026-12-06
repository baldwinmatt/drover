# Drover

Start with the [quickstart](docs/quickstart.md), [verified compatibility matrix](docs/cli-compatibility.md) and [recovery/release guide](docs/recovery-and-release.md). Local release candidates require owner provenance sign-off before publication.

See local Herdr panes, launch Claude Code, Codex or OpenCode runs, adopt running Claude Code panes and answer structured questions. Projects and workstreams have owner-set priority. See [CLI compatibility](docs/cli-compatibility.md) for the supported local launch modes and native controls.

```sh
cargo build --locked
herdr integration install claude
herdr                         # open your normal Herdr instance
# In another terminal:
./target/debug/drover open      # starts/reuses this directory's hub and signs in
```

Browser sessions use a cookie named `drover_session_<port>`, using the hub’s bound HTTP port. After upgrading from an older hub, sign in once with the login token. The hub answers only on loopback host names and refuses cross-origin changes and framing; see [Browser access and security](docs/quickstart.md#browser-access-and-security).

Known limitation: browsers do not separate cookies by port. Two hubs that bind the same port number on different machines, reached through different forwarded ports under one host name (for example `localhost` via `ssh -L`), share a cookie name and can sign each other out. Give each hub its own bound port, or use a different host name per hub, such as `127.0.0.1` and `localhost`.

Create a project and workstream in the browser. `drover open --state-dir /short/private/state` selects a different hub. Repeat calls reuse its active configuration. See [browser login and startup](docs/startup.md) for headless access and manual recovery. Hub and spoke use the host's normal Herdr instance by default; no dedicated named session is needed. Herdr must already be running.
Use `--herdr-session <name>` to target an existing named session. An unavailable override never falls back to another session. State lives in `<state-dir>/state.json` (default `./drover-data`).
Unix socket paths are limited to ~100 bytes: start `drover hub --socket /short/hub.sock` explicitly if the state dir path is long; browser login uses an adjacent socket of the same path length.

Launch: in the UI, enter an absolute working directory on a workstream, select the installed CLI and press **Launch agent**. Each launch has isolated MCP settings; shared CLI and checkout configuration are not edited.

Adopt: in the live panes table, pick a workstream and press **Adopt** on a pane Herdr reports as `claude`. Drover records the pane's terminal and agent session. A run's **Verification** column says whether the live pane still matches; only a verified run offers **Focus pane**, and the hub re-verifies before acting. A reused, replaced or vanished pane is refused, and adopting a pane that is already tracked is refused with an error naming its run; it does not open that run.

Questions: a launched run gets its own MCP server (`drover mcp`, configured for its CLI at launch) with `drover_report_status` (with an optional `completion_outcome` argument, see [Auto-close](docs/auto-close.md)), `drover_ask_question`, `drover_ask_question_batch`, `drover_get_question_batch`, `drover_get_answer`, `drover_report_artifact` and `drover_report_push` (the artifact and push tools are described in [Artifacts](docs/artifacts.md); the batch tools in [Question batches](docs/question-batches.md)). A question shows under **Agent questions** as *Waiting for owner*; answering saves it (*Answer saved*) and completes the agent's live wait, and *Delivered* appears once the tool result went out. If the wait ended first, Drover prompts the verified idle instance of the recorded conversation to retrieve the saved answer by question ID. A submitted wake is not delivery confirmation. Missing session identity, reused panes, active agents and outages leave the answer saved. The durable wake outcome prevents automatic repeat input after an uncertain reply or restart. Adopted panes have no MCP server.

Archive is an explicit owner action. A failed launch can be archived directly when Drover recorded that it stopped before requesting a Herdr launch. Other archive actions require verified terminal absence.

Trust dialog: if Claude Code asks to trust a new working directory, the run stays `launching` as **Waiting for owner** and offers **Trust folder** / **Exit** only for the verified two-option dialog. The hub rechecks the pane and exact request, reads the current selection, persists the decision and sends the required selection keys. Unknown or changed dialogs fall back to **Open pane**. A repeated decision cannot send input twice. Drover sees the dialog close and moves the run to `running`, or to `unknown` if Claude Code left the pane.

Desktop: the workspace follows the system light or dark theme and keeps **Needs you** visible while you inspect work. Workstreams show compact agent rows, counted maps and artifact groups, and recorded history. **All agent runs** shows each run’s project and workstream; **Start agent run** on a map ticket opens its existing checked launch settings.

Priority: select a project or workstream and use the **+** / **−** buttons (or `+` / `-` keys) to move between `now`, `next`, `later`, and `parked`. New and older records default to `next`. The rail shows priority and sorts workstreams within each project. Priority persists across reloads and restarts; Needs you admits only `now` and `next` workstreams, ordered by priority then age. Hidden counts show below the queue and in the rail.

Workflows: configure the project checkout and default host, save a reusable workflow, then preview and confirm a launch from a workstream. Each run retains the workflow revision and effective settings. See [workflows and the attention queue](docs/workflows.md).

Remote hosts: on the remote host start its normal Herdr instance, then run `drover spoke` (state in `~/.drover/spoke`, with a persistent spoke ID and a journal of what it did). On the hub add `--host linux=user@linux-box` (repeatable; also `--ssh-bin`, `--remote-drover`, `--spoke-socket`). The hub runs `ssh <target> drover relay` as a byte pipe to the spoke's Unix socket, binds the host to the spoke ID it first sees, and refuses control if a different spoke answers until you press **Trust the new spoke**. SSH must work non-interactively (`BatchMode`). The **Hosts** section of the rail lists each host and its state; the launch form gains a host picker. An unreachable host raises one **Needs you** item with the number of affected runs; **Dismiss warning** clears it for that outage and a reconnect ends the outage. Its runs keep their last-known state with controls off. A launch whose reply was lost is `unknown`, never retried: after reconnecting the hub reads the spoke's journal and Herdr's live state to settle it. Remote Claude runs receive scoped Drover MCP with durable offline replay; the hub never pushes binaries or restarts spokes (installs and upgrades are owner-run). Setup, upgrade, diagnostics and every default path are in [managed execution hosts](docs/spoke.md).

For an isolated named-session demo, keep the override explicit on both commands:

```sh
herdr --session drover-demo server &
herdr --session drover-demo workspace create --label demo
./target/debug/drover hub --herdr-session drover-demo
# Remote named-session override: drover spoke --herdr-session remote-demo
```

Drover records the selected session with each run. Restarting with the same selection preserves its identity; changing the selection leaves controls disabled for runs belonging to the previous session. Inherited Herdr pane targeting does not redirect Drover's configured selection.

## Tests

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
cargo build && (cd tests/browser && npm ci && npm test)   # headless Chrome UI test
```

The browser test uses the synthetic fake Herdr, so it needs only Chrome (`CHROME_PATH` overrides the lookup). CI runs both on every push to `main` and every pull request.

Archive and restore are available on workstreams and projects. Archive checks every descendant against fresh host state and refuses live or unknown panes, pending questions, saved undelivered answers and unresolved input. It never exits an agent. The confirmation explicitly covers absent runs that have not reported completion. A project archive cascades atomically; restore restores only children archived by that action, preserving earlier individual archives. Restore a parent before its children. Archived work stays out of the default rail, filter and attention queue, and cannot launch, adopt or dispatch new runs. Enable **Include archived** to find it; history, claims and source files stay intact.

Delete is available only for archived runs, workstreams and projects. **Review deletion** shows affected Drover record counts, shared artifacts retained and every recorded host checkout path left in place. Confirm by typing the current project/workstream slug or run name. The hub rechecks the preview, descendants and fresh native absence before one durable state change; changed records, live/reused panes and unknown hosts refuse deletion. Source files, Markdown claims, Git branches, PRs and panes stay unchanged. Sanitized ledger history remains; slug reservations and run-number counters prevent reuse. Deleted run capabilities reject delayed reports immediately, while exact-target remote token retirement reconciles through outages without sending pane input. Settings for missing scopes remain inert and hidden until a later settings save removes the orphan keys.

Configure hosts, effective launch defaults and restart settings in **Settings**. See [Settings and effective configuration](docs/settings.md) for flag precedence, target safety, migration and auto-close preferences.
Verified interrupt/exit methods and uncertain-action recovery are documented in [Conversation controls](docs/run-controls.md). Opt-in [auto-close](docs/auto-close.md) adds a cancellable60second grace for eligible completed runs, using those same verified Exit methods.

Artifacts, read-only GitHub observation and ledger behavior are documented in [Artifacts](docs/artifacts.md).

Each workstream shows its recorded history, newest first, with links to runs and artifacts. Older and newer pages keep the complete history reachable. Agent status, artifact and push reports are grouped into one count per UTC day; open the count to reach every report and its links. Older pages and report details keep the snapshot you opened while new events arrive; reload the latest history to see those new events. Deletions, truncation or ledger replacement invalidate the snapshot and require a reload. History reads only `ledger.jsonl`; it never copies question or answer text. A missing, incomplete or unreadable ledger is shown explicitly without disabling current workstream controls.

The history reader builds a disposable, private temporary read index with bundled SQLite through `rusqlite` (default features disabled). The ledger and state file remain authoritative. At most four snapshots are retained, each with a 2 MiB pager cache; unchanged files reuse their index after two bounded content-verification reads of the captured prefix; metadata alone never proves unchanged bytes. Scanning and paging run outside the async runtime, and each response is bounded to 100 entries and 256 KiB. The temporary index retains only validated IDs, timestamps and bounded display labels and is deleted when closed.

Maps, tracked dispatch and document-seeded runs are described in [Maps and document runs](docs/maps-and-documents.md).
