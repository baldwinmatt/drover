# Spoke PROTOCOL 6 carries the workspace operations

`PROTOCOL` in `src/spoke.rs` goes from 5 to 6 for the three Herdr workspace requests: `WorkspaceProbe`, `Workspaces` and `CreateWorkspace`. Hello lists the `herdr-workspaces` capability. The owner decided the bump in the Herdr workspace policy (ticket 17, 2026-12-06): it is intended and visible in the history.

## Does it meet the real-incompatibility test of ADR 0002?

No. The three requests are new operations that an older spoke rejects as an unknown variant, which [ADR 0002](0002-additive-changes-do-not-bump-the-spoke-protocol.md) classes as additive: no meaning, field, identity or delivery rule changes for an existing request. By that test the bump is not required, and a reviewer should not treat it as a precedent. It is recorded as an owner-directed exception, made so that a protocol number says whether a spoke can group runs and so that a hub and spoke built from this release are visibly a matched pair. No reopening of ADR 0002 is intended.

## Handshake

The hub now accepts a spoke that reports a protocol from `MIN_PROTOCOL` (5) through `PROTOCOL` (6), instead of requiring an exact match. A refusal still names both numbers, the range and both builds. Nothing a protocol 5 spoke already does changes on the wire (with two effects of newer hub checks on an older spoke: a Claude launch is refused by the hub's launch-line check, and an owner prompt's refusals settle as `unknown`; see [spoke](../spoke.md#herdr-workspaces-on-a-managed-host)): `PromptRun`, the Markview requests, `Authentication`, `Diagnostics` and the rest are the same on both. An older hub still requires exactly its own number, so a hub on 5 refuses a spoke on 6 and the owner upgrades the hub; this is the usual rule, not a new one.

## Older spoke after the bump

A protocol 5 spoke answers a workspace request with `bad_request` (unknown variant), which the hub turns into `spoke_unsupported` naming the build and capabilities (ADR 0002). For workspace grouping this is a named disabled reason, not a failure: the run launches as it does today into the host's first workspace and its detail shows "workspace grouping skipped: the spoke on host H predates Herdr workspace operations (spoke PROTOCOL 6)". Other named reasons: the spoke's Herdr lacks `workspace create` (refused), and the spoke's Herdr or link is unreachable (refused).

## Compatibility floor

ADR 0002 says the floor starts binding once a usable 0.1.1 is public and is then the protocol that release ships. If 0.1.1 ships with this change, the floor is 6 unless the owner chooses otherwise; `MIN_PROTOCOL` is where a floor is set, and raising it needs its own ADR.
