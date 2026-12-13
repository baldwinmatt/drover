# Settings and effective configuration

Open **Settings** from the header. Drover stores owner configuration in private `config.json` beside `state.json`. Saves validate the complete configuration, write and sync a replacement, and select it atomically. A settings form keeps the revision it opened; an intervening save is refused until you explicitly reload. Failed validation or a failed replacement leaves the selected settings intact.

Explicit startup flags override persisted values; persisted values override built-in defaults. A flag's effective value is shown read-only with its flag name. Repeated `--host NAME=SSH_TARGET` flags merge with saved hosts, and a same-name flag overrides only the SSH route. Its separately saved Herdr target remains in force. Remove the flag at the next startup to edit or remove that overridden route.

Host additions, route/target edits, removals and launch defaults apply immediately. A removed route has no Local fallback. Replacing a route retires its connections; its delayed enrollment or observations cannot overwrite the replacement. Each historical run retains its host, spoke and Herdr target. A changed or unsupported configured target refuses control rather than rewriting those records. Choosing **Automatic** for Local is a persisted selection of the running hub endpoint, so clearing an explicit target stays cleared after restart. An untouched migrated target remains intact until the owner explicitly changes it. Herdr Core targets can be stored and displayed but cannot execute in this release. Socket and machine overrides are likewise refused when unsupported by the TUI adapter.

Defaults supply the CLI, agent kind, host, model and task instructions when a launch has no more specific selection. Workflow fields, project host selection and explicit launch choices take precedence. Models belong to their configured CLI and are not carried to a different selected CLI. An explicit `none` kind remains none. Every new run freezes the effective values it used; later edits do not change them. A direct launch without an optional task opens an idle agent and never submits configured instructions as a task by themselves.

Listen address, Herdr executable/session, SSH executable, remote Drover executable and spoke socket are restart settings. Settings shows both their active values and saved pending values. Existing and newly added routes keep the active transport executable paths until the hub restarts. Saving does not restart a hub, agent or Herdr. Service ownership and restart controls are a separate capability.

The current CLI-selected state directory is authoritative. A proposed migration destination never causes an automatic copy, redirect or reopen. First finish and exit this hub's active agent runs, including idle agent CLIs: existing run-scoped MCP socket addresses do not move automatically. Then stop the hub. Back up the complete state directory privately and copy every entry to a private destination directory (mode `0700`), preserving private file permissions. Reopen explicitly with `drover hub --state-dir /absolute/destination`, repeating required startup overrides. Verify IDs, conversation and target pins, configuration and history before retiring the original. Never run both copies at once. Starting an empty destination creates a separate hub. An explicit `--state-dir` selection remains read-only in Settings.

Project auto-close preferences default to off; workstreams inherit unless explicitly overridden. These are eligibility preferences, never an implicit archive or delete. Deleted-scope preferences are ignored and omitted from Settings, and the next successful settings save removes those orphan entries. Deleting state does not claim an atomic transaction across both state and configuration files.

Settings runs [structured host diagnostics](diagnostics.md) for Local or a selected configured host, with separate Pass/Fail/Warn/Unable totals, exact target/context, observation age and explicit Re-check. CLI diagnostics remain available through `drover doctor --socket <hub-socket>`, using the daemon socket printed at startup; `--state-dir` explicitly includes service environment metadata. No credentials are read or changed by saving settings.

## TOML files

When `config.toml` or `settings.toml` exists beside `state.json` (the owner-data directory), Drover reads those instead of `config.json`; without either, `config.json` keeps working.

- `config.toml` holds how Drover connects: `[[hosts]]` (`id`, `target`, optional `herdr_target`), `local_target` with `local_target_selected`, and `[restart]` (`listen`, `herdr_bin`, `herdr_session`, `ssh_bin`, `remote_drover`, `spoke_socket`). `restart.state_dir` no longer exists.
- `settings.toml` holds how it behaves: `[defaults]` (`agent_kind`, `cli`, `model`, `instructions`, `host`). The settings dialog edits this file.
- Auto-close preferences are stored as `auto_close = true|false` on the project or workstream entry in `registry.toml`, so deleting the scope deletes its preference.
- A missing file means built-in defaults. Unknown keys are errors, except the reserved names `jobs`, `web_tunnel` and `ledger_backup`, which are accepted and preserved untouched.
- Files are read only at startup. A parse or validation error refuses start with the file, line and reason (`drover doctor` runs the same check). No file stores a revision: the hub keeps one in-memory revision for all files, set at load and bumped per save, and a stale dialog is refused until you reload.
- Saves rewrite only the files that changed, each atomically (temp file, fsync, rename, fsync of the directory), in the order `settings.toml`, `registry.toml`, `config.toml`, editing in place so your comments and ordering survive. If a later write fails, the earlier files are restored to their prior bytes and the save reports failure. If that restore also fails, the hub keeps its old in-memory settings, reports it, and leaves a `config-rollback-failed` marker in the state directory that `drover doctor` flags. There is no cross-file transaction: check the files if you see that warning.
- Hand edits made while the hub runs are not loaded until restart, and a save refuses to overwrite a changed `registry.toml`.

## Settings in the browser

Configure hosts, effective launch defaults and restart settings in **Settings**. See [Settings and effective configuration](settings.md) for flag precedence, target safety, migration and auto-close preferences.
