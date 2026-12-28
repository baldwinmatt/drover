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

`drover queue` and `drover runs` print Needs you and the run list from a running hub, with `--json` for scripts; see [Command line](docs/run-api.md#command-line).

Hub and spoke use the host's normal Herdr instance by default. Browser sign-in, remote hosts, archive and delete, history and settings are covered in the reference docs below.

## Reference

- [Quickstart](docs/quickstart.md)
- [Browser login and startup](docs/startup.md), including Herdr sessions, browser security and session cookies, and [Settings](docs/settings.md)
- [Launch, adopt and questions](docs/launch-and-adopt.md) and [Workspace and priority](docs/workspace.md)
- [Workflows and the attention queue](docs/workflows.md) and [Maps and document runs](docs/maps-and-documents.md)
- [Conversation controls](docs/run-controls.md) and [Auto-close](docs/auto-close.md)
- [Artifacts](docs/artifacts.md) and [Question batches](docs/question-batches.md)
- [Coordination between runs](docs/coordination.md)
- [Managed execution hosts](docs/spoke.md) and [Herdr workspaces](docs/herdr-workspaces.md)
- [Archive, restore and delete](docs/archive-and-delete.md) and [Workstream history](docs/history.md)
- [Tests](docs/tests.md)
- [CLI compatibility](docs/cli-compatibility.md) and [recovery and release](docs/recovery-and-release.md)
