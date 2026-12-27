# Workspace and priority

## Desktop

Desktop: the workspace follows the system light or dark theme and keeps **Needs you** visible while you inspect work. Workstreams show compact agent rows, counted maps and artifact groups, and recorded history. **All agent runs** shows each run’s project and workstream; **Start agent run** on a map ticket opens its existing checked launch settings.

## New project

**+ Project** on the rail creates a project from a name alone. **New project wizard** also asks for its slug and initial priority, the hosts it runs on, its default host and a checkout path on each.

Each path is checked on its own host before the project is created. For a missing folder, choose **Create folder** or **Create folder and git init**, or continue without creating it. Creating a folder on a managed host needs a spoke with the `create-directory` capability; an older spoke can still check paths. Hosts are added in [Settings](settings.md), not in the wizard.

## Priority

Priority: select a project or workstream and use the **+** / **−** buttons (or `+` / `-` keys) to move between `now`, `next`, `later`, and `parked`. New and older records default to `next`. The rail shows priority and sorts workstreams within each project. Priority persists across reloads and restarts; Needs you admits only `now` and `next` workstreams, ordered by kind (blocked agents first, finished agents last), then priority, then age. Hidden counts show below the queue and in the rail.
