# Artifacts and GitHub observation

An artifact can attach to a project, a workstream, or both. Workstream artifacts are grouped as PRs, Docs and Links. **Detach** submits the displayed attachment revision and removes that attachment; the artifact, other attachments, reporting runs and history remain. You can attach a URL, a managed-host absolute path, or an existing artifact ID on the project or workstream page.

A PR is identified by its case-insensitive GitHub repository and PR number. Other web artifacts use their URL. Files use host and resolved absolute path; local symlinks resolve before identity lookup, including before a following `..`. Missing tails keep their resolved ancestor. Non-regular files such as FIFOs are refused before a nonblocking access probe; a directory is accepted as a Markdown collection root. A remote file remains explicitly unverified until its host can verify it. Missing or inaccessible references stay visible. A path whose parent cannot be searched keeps an explicitly unverified identity until access returns. Recovery reconciles path aliases and attachment scopes without duplicating active attachments or undoing a detach. Embedded URL usernames and passwords are rejected.

Agents can call `drover_report_artifact` or include an `artifacts` array in `drover_report_status`. Each entry uses this shape:

```json
{
  "report_id": "unique-report-17",
  "reference": {"kind": "url", "url": "https://github.com/example/project/pull/42"},
  "title": "Implementation PR",
  "handoff": true
}
```

File references use `{"kind":"file","host":"local","path":"/absolute/path/design.md"}`. Optional `group` is `doc` or `link`; GitHub PRs are recognized automatically. Detach retries cannot remove a newer reattachment: an outdated revision is refused and the owner must refresh.

A report automatically attaches to the reporting run's workstream and retains its provenance. Reuse a report ID only for an exact retry in that same run. Replaying an old report does not undo a later detach or create another handoff. A genuinely new report ID reattaches and can create a fresh handoff.

An explicit PR handoff creates an owner acknowledgment item. Acknowledgment is durable and independent of GitHub merge/review state. Ordinary reports and manual attachments do not create attention. An agent handoff inherits its run workstream's priority. GitHub discovery items inherit the explicitly watched project's priority.

## Map types and registration

Reports may add `"type":"map"` (or `"doc"`) alongside the existing group. Drover verifies file content and location on the source host: a `Label: wayfinder:map` line, or `.scratch/<effort>/map.md` beside an `issues/` directory, identifies a map. Verified detection wins over the declaration. Unreadable or unavailable sources still attach as generic Docs with a possible-map hint when declared as a map. Detection never reads remote paths from the hub filesystem. The `Label: wayfinder:map` line is a convention the source host's agent or owner writes, not proof of authorship: any document containing it is treated as a map once its content is verified. Treat map detection as identifying how to display the document, not as trust in its contents.

Use the artifact's **Artifact type** picker to choose a sticky owner override; **Automatic** clears it. Recognized files show **Tracked map** when already registered. Otherwise **Register as tracked map** previews the source host, checkout and relative path for confirmation. The source and configured checkout are checked again at confirmation. Reporting, correcting a type and registering a map never start an agent or claim a ticket. Shared attachments retain the same artifact and classification. Tracked-map links require the current configured checkout and verified source identity, including its spoke/session. A host rebind or checkout edit must match the tracked source context before a link appears.

## Open Markdown artifacts in Markview

A local file or directory artifact opens in a Markview session that Drover starts, owns and stops on the hub host. Click the artifact title, or use **Open in Markview** or **Review in Markview** in its details (also on a run's reported artifacts). URL artifacts keep their links, and an artifact on another host shows that Markview opens only hub-host artifacts. Attaching a directory is allowed for this purpose; it cannot seed a document run.

- **Root.** The verified, resolved attachment is the boundary. A directory is its own root and opens as a recursive collection (`--serve --recurse`). A Markdown file is served alone and its resolved parent directory is the root. The path is re-resolved at every open: a symlink swapped in, a `..` through a link or a missing file is refused with "Source changed" or "Source missing", never widened to a parent. Markview itself also refuses documents that resolve outside the root, and Drover shows its message.
- **Comments.** Drover creates `.markview/` at the root so comments stay inside it, records that it did so in `state.json` and never deletes it. An existing `.markview/` is left alone and not recorded as Drover's. If the root is read-only, the session starts without `--annotate`, says "Read-only session", and a review is refused because it could not save comments.
- **Markview probe.** Drover runs `markview --help` and requires the flags it uses (`--serve`, `--annotate`, `--daemon`, `--review`, `--annotations`, `--recurse`, `--port`, `--no-open`, and `--gate` for a review); it pins no version. A missing or older binary shows "Markview missing or too old". `DROVER_MARKVIEW_BIN` overrides the `markview` found on PATH.
- **Reuse.** Reopening reuses a session only if its PID, start time and argv (flags, port and target) still verify and the port answers. A changed source stops the stale session and starts another. A free port is chosen for each session and the viewer is `http://127.0.0.1:<port>/` on the hub host; reaching it from another machine is not provided here. Markview has no bind or host flag (its help says it binds 127.0.0.1), so Drover cannot pass one. Instead, after the listener answers it runs a best-effort check: it asks which address this host would use to reach the wider network and refuses the session if the port also answers there. This looks at one interface only, so it is a safeguard and not a proof (it misses a wildcard listener on a host with no default route, and a firewall can hide one). The `lsof` assertion in the real test is the actual evidence. The real e2e test also confirms the actual listener with `lsof` (result: Markview listens on `127.0.0.1:<port>` only).
- **Refused roots.** Drover refuses a root that is `/`, your home directory or an ancestor of it, contains or is inside the hub state directory, contains the GitHub token file, or is inside `.ssh` or `.gnupg`, with "Choose a narrower folder". A `.md` file directly in your home directory is therefore refused. Also refused: `.aws`, `.kube`, `.config/gh` and `.docker` under HOME (the folder, one inside it, or one containing it), the token file after resolving symlinks, relative paths and `/var` style aliases, and every root when HOME is unset. A root that contains a nested credentials folder deeper below is your choice. The source is re-resolved just before Markview starts, but Markview opens the path itself afterwards, so a swap in that short window is not prevented. A symlink inside an existing `.markview/` is Markview's concern, not Drover's.
- **One kind at a time.** Opening a viewer never touches a waiting review and a review open never touches a viewer; each kind is reused and replaced only by its own kind.
- **Review.** **Review in Markview** runs `markview --review --gate --no-open`. Approval needs exit code 0 and an approving final `Review:` stdout line. Changes requested is honored from either the line or exit code 2. A failure exit, a signal, or an unknown code (after a hub restart) never approves from stdout alone; with the code unknown, `markview --annotations` may confirm an approving line, otherwise the verdict is recorded as unknown with the open comments. Drover stores no Markview token and uses no Markview agent API.
- **Stopping.** Serve sessions stop 30 minutes after the last open or reuse (`DROVER_MARKVIEW_IDLE_SECS` shortens it for tests). A review waiting for a person is never idle-stopped, because that would discard the verdict; it ends at a verdict or **Stop session**. Opens of one artifact are serialized, so concurrent clicks share one session. Every stop first verifies the PID's recorded start time and its exact command line (flags, port and target) and never signals a mismatch. If the process listing itself fails, the record is kept and the stop can be retried. Drover will not start a session whose start identity it cannot record. Logs and review output are under `<state-dir>/markview/`.

## Read-only GitHub access

Add a repository and your individual GitHub login on the project page. Drover searches only selected repositories for owner-authored PRs, individual review requests and reported PRs. Attached PRs outside the watch list are fetched individually without adding their repository to the watch list. The hub polls every 60 seconds; **Refresh GitHub** refreshes immediately. Provider failures retain last-known state and show access status.

Public repositories work without a token, subject to GitHub rate limits. For private access, set `DROVER_GITHUB_TOKENS_FILE` before starting the hub. It names a private (0600) JSON file mapping lowercase resource-owner logins to fine-grained read-only tokens:

```json
{"example-org": "YOUR_FINE_GRAINED_TOKEN"}
```

Use a separate token for each GitHub resource owner and select only the needed repositories in GitHub.

To set up private access (the same steps appear under **? GitHub setup help** beside the watch form):

1. In GitHub, create a fine-grained personal access token. Set the resource owner to the repository's owner (the account or organization in the URL).
2. Grant read access to Pull requests, Commit statuses, Checks, Administration and Contents, plus Metadata. Pull request reads need Pull requests; check and status reads need Checks and Commit statuses; branch protection and rules reads need Administration and Contents.
3. Save a JSON file with mode 0600 that maps the lowercase owner login to the token, as above.
4. Set `DROVER_GITHUB_TOKENS_FILE` to that file's path and restart the hub. Drover re-reads the file on each refresh.

"Your GitHub login" is matched against pull request authors and requested reviewers. It does not select the token; the repository owner does. The UI never shows or accepts a token. Each watch card shows only whether a credential is configured for its owner.

Drover makes only GET requests, never reviews, merges, comments or changes GitHub. Credentials are held in memory and are absent from state, responses, process arguments and ledger events. No token is forwarded to a test API or a redirect.

The observer queues active direct review requests on first sync. Each watch establishes its baseline for each successfully observed PR after repository access succeeds; failed polls and inaccessible individual PRs do not consume that baseline. Existing changes-requested reviews and required-check failures establish a baseline; a new review or a required check that recovers and fails again creates a new occurrence. Withdrawing a review request or definitively recovering a check clears its occurrence. Pending, missing-producer or inaccessible check results retain that check’s previous failure until a definitive result arrives. Other checks can independently fail or recover in the same observation. Each watch and PR retains an observable baseline for each required producer identity. Readable policy, pending results and inaccessible APIs do not establish that baseline. A check’s first definitive failure is historical baseline; only a later observed recovery followed by failure creates a new occurrence. Shared artifacts and other watches cannot establish this watch’s check baselines. Removing a watch or changing its owner retires that watch’s provider attention while preserving handoffs, attachment state and acknowledgment history. Acknowledgments remain cleared across refresh and restart. Required check identities include their configured GitHub App/integration ID. A result from another app with the same name cannot satisfy or fail that identity. Classic protection and branch-rules policy must both be known before a failure can be cleared; a 404 is treated as absence only when the branch is independently observed unprotected. Unavailable or incomplete rule/check access is shown explicitly and retains the previous failure baseline. Approvals update the artifact and ledger without creating attention. Watch results carry an immutable watch ID and owner login, so changing the owner or replacing a watch invalidates an in-flight result.

The implementation follows GitHub's [fine-grained token permissions](https://docs.github.com/en/rest/authentication/permissions-required-for-fine-grained-personal-access-tokens), [pull requests](https://docs.github.com/en/rest/pulls/pulls), [review requests](https://docs.github.com/en/rest/pulls/review-requests), [reviews](https://docs.github.com/en/rest/pulls/reviews), and [branch rules](https://docs.github.com/en/rest/repos/rules) APIs. `DROVER_GITHUB_API_BASE` permits only the official API or a credential-free loopback HTTP fixture.

## Explicit push reports

`drover_report_push` records a run's explicit report; it never runs git or pushes a ref:

```json
{"report_id":"push-report-17","repository":"example/project","reference":"refs/heads/feature","sha":"0123456789abcdef0123456789abcdef01234567"}
```

Use the same report ID only for an exact retry. Repository, full branch/tag ref and, when supplied, full commit SHA are validated and stored with the reporting run, project and workstream. SHA is optional when it is unavailable; such a report preserves explicit run/repository/ref attribution without matching provider commit evidence. The ledger records the agent's claim with that attribution. A later GitHub observation of the same repository and head SHA links a separately attributed `push_evidence` entry to the explicit report. Observing a matching SHA alone never invents a push report or identifies who pushed.

A spoke resolves local file paths and probes access on the execution host before recording an artifact report. Its durable execution-file observation retains the original path, resolved host/path identity and access status; inaccessible parents remain provisional. The hub never resolves a remote path against its own filesystem. Replay validates the registered run, host, spoke, pane, terminal and conversation before applying an artifact or push report, and commits the transport receipt with the report.

Artifact and push reports use the same payload validation before offline enqueue and at hub application. Invalid references, handoffs, IDs, titles, repositories, refs and SHAs receive errors without changing the durable outbox. Execution hosts retain report-ID bindings across restart to reject a different payload reusing an ID.

A disconnected spoke can acknowledge artifact, push or status reports as **queued durably on the execution host**. This acknowledgment does not claim that the hub has applied them.

## Durable state and ledger

`state.json` owns artifact identity, attachment history, report IDs, current provider observations and owner acknowledgments. The queue and attachments restore from state without `ledger.jsonl`.

`ledger.jsonl` contains one JSON event per line. Events have stable IDs, timestamps, actor, project/workstream/run/artifact IDs and safe references. Existing run launch/adoption/outcome, status report, question/answer/delivery, native decision, priority, attachment/report/handoff/acknowledgment and meaningful GitHub observation changes are recorded. Owner actions also record `workstream_created`, `run_named`, `run_archived`, `run_restored`, `question_dismissed`, `input_uncertainty_acknowledged` and `artifact_identity_reconciled`. Older ledgers may contain `run_moved` records, which are still read and shown in history; nothing emits that kind, because runs cannot move between workstreams. The shipped workstream history timeline reads these events, groups status reports, and links entries to their runs and artifacts. It reports missing, incomplete or unavailable ledger data while current work remains usable.

The state commit includes a durable event outbox. The ledger flush deduplicates IDs and repairs an interrupted final append. If ledger writing fails, owner state remains committed and pending events replay after storage recovers. Question/answer text, launch prompts, pane contents, document contents and token values are never copied to the ledger; URL query strings and fragments are removed from ledger references. Status reports produce an event reference rather than copying their text. Document runs record only the fixed document-read outcomes `read` or `unreadable`; summaries and read-error details remain in private state. Complete malformed ledger lines are skipped and preserved byte-for-byte, while history marks the projection incomplete. Genuine flush failures appear as a persistent “Ledger not recording” warning until recording recovers.

The `skipped_records` count in `/api/ledger` covers malformed complete records in the entire ledger. These records are preserved. Authenticated owners can inspect `/api/ledger` and explicitly remove a history entry with `POST /api/ledger/<event-id>/delete`. Unknown event IDs and synthetic history aggregate IDs are refused. A durable tombstone prevents outbox replay from restoring a deleted entry. If physical removal fails after the tombstone commits, the API reports partial success with `purge_pending`; opening or flushing the store retries removal. This removes the history entry, not its artifact or private run record.

## Verification

Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo build`, then `npm ci --prefix tests/browser && npm test --prefix tests/browser`. The artifact Chrome suite uses a read-only synthetic GitHub API and checks report replay, scoped detach/reattach, identity reuse, recurring triggers, acknowledgments, provider failure and restart without the ledger. Rust tests cover atomic failures, local file aliases and credential/private-text exclusion.
