# Archive, restore and delete

## Archive

Archive is an explicit owner action. A failed launch can be archived directly when Drover recorded that it stopped before requesting a Herdr launch. Other archive actions require verified terminal absence.

Archive and restore are available on workstreams and projects. Archive checks every descendant against fresh host state and refuses live or unknown panes, pending questions, saved undelivered answers and unresolved input. It never exits an agent. The confirmation explicitly covers absent runs that have not reported completion. A project archive cascades atomically; restore restores only children archived by that action, preserving earlier individual archives. Restore a parent before its children. Archived work stays out of the default rail, filter and attention queue, and cannot launch, adopt or dispatch new runs. Enable **Include archived** to find it; history, claims and source files stay intact.

## Delete

Delete is available only for archived runs, workstreams and projects. **Review deletion** shows affected Drover record counts, shared artifacts retained and every recorded host checkout path left in place. Confirm by typing the current project/workstream slug or run name. The hub rechecks the preview, descendants and fresh native absence before one durable state change; changed records, live/reused panes and unknown hosts refuse deletion. Source files, Markdown claims, Git branches, PRs and panes stay unchanged. Sanitized ledger history remains; slug reservations and run-number counters prevent reuse. Deleted run capabilities reject delayed reports immediately, while exact-target remote token retirement reconciles through outages without sending pane input. Settings for missing scopes remain inert and hidden until a later settings save removes the orphan keys.
