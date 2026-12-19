# Native hub service

Use the same selected state directory for every command:

```sh
drover service install --state-dir /short/private/drover
drover service start --state-dir /short/private/drover
drover service status --state-dir /short/private/drover
drover open --state-dir /short/private/drover
```

Installation writes a per-user, per-state native definition and enables login startup. It does not start Herdr or a spoke. Start launches the hub immediately. Stop leaves the login definition enabled while stopping this hub; on macOS it unloads this exact job so KeepAlive cannot respawn it. Uninstall stops/removes only the matching owned unit and installation record. State, configuration, auth token, MCP files, history and logs remain.

```sh
drover service stop --state-dir /short/private/drover
drover service uninstall --state-dir /short/private/drover
```

macOS uses a LaunchAgent in the user's `Library/LaunchAgents`, with RunAtLoad, failure restart and a five-second throttle. Linux uses a systemd user unit enabled for the user manager's default target, Restart=on-failure and a five-second delay. Explicit start can clear a native restart-rate-limit failure. Login startup means a new native user-manager/login session; an already-running Linux manager, including a lingering manager, is not a new login bootstrap. Drover does not change lingering or login configuration.

The installation records the absolute Drover executable, selected canonical state/config identity, PATH and resolved Herdr executable. Relative/empty PATH entries are frozen against the installation command’s cwd so later service starts never reinterpret them from the state directory. Moving/removing that Drover binary breaks the unit until reinstallation. Installation uses persisted settings; temporary flags from a previously run foreground hub are not imported. Reinstall explicitly to capture a changed PATH or installed Herdr path: `drover doctor --fix --yes --state-dir <dir>` does it for you when a `service PATH` warning says the invoking PATH resolves the program. It prints, then runs, `drover service uninstall --state-dir <dir>` and `drover service install --state-dir <dir>` in that order, because install does not rewrite an existing unit. It is skipped, with the reason, when no service is installed or an unmanaged hub holds the state lock. If uninstall fails nothing else runs; if install fails after uninstall succeeded, doctor reports that no service is installed, adds a failed `service PATH refresh` check and exits nonzero. The refresh stops this service's hub and leaves it stopped, because uninstall stops it and install only enables it, so in-flight work on that hub is interrupted. Afterwards run `drover service start --state-dir <dir>` (or `drover open --state-dir <dir>`) to start it again. After a failed or timed-out uninstall, doctor re-checks whether the service is still installed and says which state it is in; an installation that cannot be verified is reported as "not known to be removed", not as still installed. The re-check and the uninstall are not atomic, and nothing re-checks the service between them. After a killed or timed-out install a stale unit can remain and `service install` then reports that the unit already exists: run `drover service uninstall --state-dir <dir>` if needed, then the exact install command shown in the FAILED message. The refreshed service runs the binary that doctor was run from. Status reports missing service-environment tools and the selected current Herdr path, without reading credentials or invoking authentication remedies.

With no `--state-dir` the unit carries no state argument and follows the XDG tiers. Only state selection and the internal installation identity appear in unit arguments. Listen, Herdr/session, SSH and launch configuration remain persisted settings and keep their normal flag provenance. Each native start reloads the selected directory's saved configuration. A changed state-directory destination is never followed; migration requires finishing/exiting active agent CLIs, stopping and uninstalling the old service, privately copying all durable state, then explicitly reinstalling/opening the destination. Uninstall before copying so a copied service installation cannot claim the old state identity.

The authenticated Settings page displays native ownership and permits restart only when the manager PID, generated unit, installation generation and current process identity all match this hub. Restart confirms the saved configuration revision and stores immutable request intent before the native operation. Repeated request IDs return the existing receipt. Lost confirmation, hub loss and reconnect never resend a restart. The browser records restart recovery before sending and counts it once alongside other uncertain actions. Check service and reconnect use only authenticated status reads for that exact request ID. Missing, unrelated or incomplete receipts remain unknown; a known not-sent receipt permits a new explicit request after reviewing settings. A verified new service-owned process can settle availability while leaving historical delivery unproven. Late reply failure cannot resurrect settled recovery. After restart, use `drover open` for this same directory to establish a fresh browser login, including when the port changed. Herdr and agent panes remain independently owned.

`drover open` checks installed service ownership before normal foreground discovery. It starts/reuses that native service and verifies the actual authenticated Unix peer PID. It never falls back to starting an unmanaged hub on a service error. A direct foreground hub command refuses an installed service state unless launched with its generated internal identity. Unrelated files, altered generated units, native drop-ins or another registered unit are not overwritten or stopped.

## Platform references

- [Apple launchd user-agent lifecycle](https://developer.apple.com/library/archive/documentation/MacOSX/Conceptual/BPSystemStartup/Chapters/CreatingLaunchdJobs.html), plus installed `launchctl(1)` and `launchd.plist(5)` for bootstrap/bootout, SuccessfulExit, RunAtLoad and ThrottleInterval.
- [systemd service semantics](https://www.freedesktop.org/software/systemd/man/systemd.service.html), plus [pinned systemd255 systemctl documentation](https://github.com/systemd/systemd/blob/v255/man/systemctl.xml) and native `systemd.exec(5)` for user operations and escaping. The disposable native acceptance guest uses systemd255; this implementation does not assume the newest man-page-only directives.

## Verification commands and checkpoint

Default browser regression is safe for the ordinary browser suite: it uses an unmanaged synthetic-Herdr hub and simulated ownership only to test UI pending-intent handling. It never invokes a native manager. Native manager demos require an explicit coordinated window:

```sh
python3 tests/native-service.py --binary /absolute/candidate/drover --herdr /absolute/herdr
DROVER_NATIVE_SERVICE_TEST=1 node tests/browser/service.test.mjs --native-service --live-herdr
```

The browser native mode also requires HERDR_ENV=1 and uses only a new named owned Herdr server. The fixture, rather than Drover's service, starts/stops that server. For isolated Linux real-login acceptance, `--keep-enabled` leaves only its fresh fixture service stopped/enabled and reports the exact state/unit. An external admin observer must confirm the last logout stops that user's manager, then a fresh actual login must start the enabled hub before explicit cleanup with the same candidate/state. Do not use this option on the owner's macOS login or leave an untracked fixture installed.

For review before native installation, the CLI fixture accepts `--state-dir` and browser fixture accepts `DROVER_SERVICE_TEST_STATE`, each requiring a new absolute task-prefixed directory. `tests/linux-service-login.py --run` coordinates the supplied disposable task VM using an already built arm64 Linux candidate, separate test/admin SSH wrappers, complete last logout and fresh actual PAM login. Its optional `--stage-dir` and `--state-dir` pin reviewable new guest paths. The last-logout observer uses the separate admin SSH transport with noninteractive sudo only for read-only protected runtime metadata. The native fixture and fresh PAM login remain under the test user. A failed gate preserves its unit, stage, state and private evidence for separately scoped inspection; do not reconnect the test user or repeat the lifecycle before reviewing the failure.

The ordinary browser fixture covers exact receipt identity, missing and unrelated receipts, queued/attempted uncertainty, known not-sent, lost replies, late transport failures, reconnect counts and offline guards without invoking a native manager. Its runtime assertions require a coordinated verification window on the candidate being reviewed.

For the separate Linux parser gate, build the library test executable from the exact candidate outside the native acceptance guest, then run it as the non-root test user with:

```sh
/absolute/library-test-executable --exact service::tests::systemd_parser_preserves_rendered_working_directory_paths --ignored --nocapture
```

This gate invokes the actual systemd 255 parser against generated noninstalled units and checks exact normalized working directories, including spaces, quotes, backslashes, percent signs and trailing whitespace. It does not install a unit or exercise service lifecycle. The native macOS and Linux fixtures provide separate lifecycle evidence. macOS owner logout must not be used as an acceptance step; report native bootstrap separately from an unperformed full logout/login.
