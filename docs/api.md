# Rank API

Projects and workstreams list by priority, then rank (see the glossary). Rank is the stored position in the state file's `projects` and `workstreams` arrays, so it adds no persisted field and older state files load in their existing order. `GET /api/overview` returns both lists in this order. The attention queue ignores rank.

## Move

- `POST /api/projects/:id/move`
- `POST /api/workstreams/:id/move`

Body: `{"direction": "up"}` or `{"direction": "down"}`. Any other value is a 422.

The item swaps with its nearest neighbour in the same bucket: for a project, every unarchived project with the same priority; for a workstream, every unarchived workstream of the same project with the same priority. Neighbours in other buckets and archived items are skipped, and they do not occupy rank positions.

- Success returns the same shape as the priority endpoints: `{"ok": true, "project": ...}` or `{"ok": true, "workstream": ...}`.
- Moving past the bucket edge, or moving an archived item, succeeds and changes nothing.
- An unknown ID is a 400 with an error message, as for the priority endpoints.
- The new order is saved before the call returns. If the save fails, the order in memory is restored and the call fails.
- Owner authentication applies, as for the other owner actions.
