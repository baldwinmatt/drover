# Additive changes do not bump the spoke protocol

`PROTOCOL` (in `src/spoke.rs`; 6 after [ADR 0003](0003-protocol-6-workspace-operations.md), an owner-directed bump that does not meet this test) is compared by number at the hub/spoke handshake and refuses a mismatch. It changes only for a real incompatibility. Everything else is additive and leaves it alone:

- A new optional field on an existing request, reply or Hello (`#[serde(default)]`; peers ignore fields they do not know). `build` and `capabilities` in Hello are examples.
- A new operation, offered under a capability name in Hello's `capabilities` list.

A real incompatibility is a change an older peer would mishandle without knowing: a changed meaning, a removed or newly required field, or a changed identity or delivery rule. It needs a bump and a recorded reason; a proposed bump that is only additive is reopened instead.

## Older peer behaviour

An older spoke that receives an operation it cannot deserialize answers `{"ok":false,"error":{"kind":"bad_request","message":"bad request: unknown variant ..."}}` and keeps the connection open. The hub turns that reply into the error `spoke_unsupported`, naming the operation, the spoke's build label and its capabilities (read from a fresh Hello), so the owner sees why the feature is disabled and what to upgrade. A spoke without `build` or `capabilities` reads as an unknown build with none reported. An older hub ignores new Hello fields. `RenameTab` (capability `herdr-tab-rename`) relies on this reply alone, because a rename is cosmetic, so one refused request is cheap. For managed Codex and OpenCode, the hub checks the verified connection's Hello for `managed-codex-opencode` on each connection before preparing the run, creating its tab or starting the CLI. Claude keeps its existing request and reply shapes. The capability and optional tab field leave the protocol at 6.

## Compatibility floor

No floor binds today: nothing is public and no spokes run, so the protocol may change freely. The floor starts binding once a fully usable 0.1.1 is public. It is then the protocol that release ships (5 at the time of writing; the hub now accepts 5 through the current protocol), and hubs accept that protocol through the current one. Raising it needs its own ADR. Cargo stays at 0.1.0; the build label identifies differing builds.

## Consequences

- Installs stay owner-run. The hub never pushes binaries or restarts spokes; it reports build and skew.
- Reviewers check each protocol change against the list above before accepting a `PROTOCOL` bump.
- The disabled-reason mapping covers top-level operations only, and only when the unknown variant is the operation the hub sent. The `Agent` request's inner payload fails with a different error shape that is not covered or verified here.
