---
name: task-ledger
description: "Use the MaxLogic tasks CLI to find projects, read and edit tasks, inspect dependencies, compare or restore history, manage attachments and links, and report changes and decisions across projects."
metadata:
  author: Pawel Piotrowski
  version: "2.0.0"
---

# Task Ledger

Use the installed `tasks` command for the shared backlog. Follow the user's
scope and the project's rules about who may write. Markdown exports are
snapshots. Never edit a database or export to change the backlog.

Before comparing or restoring versions, handling attachments, looking up
projects, reporting across projects or managing links, read
[History, attachments and cross-project commands](references/operations.md).
Projects, reports and qualified links work outside a project directory.

## Identity before access

For work within one project, read the selected task and rules together from
its directory. For a queue, start with `tasks rules show` and a bounded list.

```text
tasks show APP-12 --rules
tasks list --limit 30
```

- Resolution order is `--project UUID`, `TASKS_PROJECT`, nearest `.tasks.json`
  walking up from the current directory, then the longest registered ancestor
  path. A nested project can override its parent. Worktrees with the same
  identity share the same tasks without rebinding.
- The identity file contains only a canonical lowercase `project_id` UUID.
  A symlink to a regular file of at most 4 KiB is valid. An invalid nearer
  file stops discovery. Report any missing, malformed, unknown or unexpected
  project identity. Never guess from a directory name, invent
  a UUID, switch authorities, initialize or migrate to get past an error.
- Only for authorized setup, bind a verified existing project with
  `tasks bind --root PATH --project UUID` or initialize a genuinely new one
  with `tasks init --root PATH --key APP`. Use the supplied key. Read it with
  `tasks project-key` and change it only on request with `tasks project-key --set NEW`.
- Use the enrolled HTTPS profile. Enroll Windows and WSL separately. A
  `--data-root` directory holds client state and pending requests. For tests,
  use a unique directory, a synthetic signing key and a dedicated test server.
  A new directory alone does not isolate a project on a shared server.

Write references as `APP-012`. Within that project `app-12`, `T-12` and `12`
also work. Unkeyed projects display `T-012`. Keep historical text intact.
For another project's task, resolve its project first. A qualified reference
in prose does not create a relationship or a prerequisite. Use
`tasks enrich --file notes.txt` to annotate recognized task references with
titles, including known references to other projects, without editing tasks.

## Read only the needed records

The table omits `tasks`. Read text by default. Use `--format json` to parse
fields, versions or pagination. Check `tasks --help` and command help for
availability when clients differ. Stop if a required operation is missing.

| Need | Command |
| --- | --- |
| Runnable work | `list --limit 30` |
| All unfinished states, including drafts | `list --open --limit 30` |
| Open decisions | `list --needs-human --limit 30` |
| One state, regardless of readiness | `list --status blocked --limit 30` |
| Awaiting verification | `list --status to-verify --limit 30` |
| Label filter | `list --open --label storage --limit 30` |
| Complete tasks and prerequisites | `show APP-12 APP-14 APP-20` |
| Find intent, including completed work | `search "shutdown" --ranked --limit 20` |
| Word prefixes | `search "shut" --ranked --prefix --limit 20` |
| Literal substring | `search "shutdown" --limit 20` |
| Impact of finishing prerequisites | `unlocks --limit 20` |

Follow every page needed for the request. Pass `next_after` unchanged to
`--after` for lists, literal search and history. Ranked search and `unlocks`
use `--offset`. Retrieve full bodies only for selected candidates. Read rules
once per session before changes. Plain `show` omits them.

Default `list` includes `todo` and `in-progress` tasks whose prerequisites are
all `done` or `to-verify` and which have no `needs-human` gate. An empty page
cannot establish that all work is done. `draft`, `blocked` and `to-verify` are
open too. `to-verify` means implemented and focused-tested, awaiting broader
verification. It counts for readiness and `unlocks` but cannot satisfy the
completion check.
Distinguish direct dependents from those immediately runnable after completion.
Priority runs from P0 (highest) to P3 and defaults to P2. It never overrides
dependencies. A status change to `in-progress` grants no exclusive lock.

## Write with the observed version

```text
tasks create --title "Fix shutdown ordering" --body-file task.md --status todo --priority P2 --labels lifecycle
tasks update APP-12 --expect-version 3 --status in-progress
tasks update APP-12 --expect-version 4 --body-file revised.md --deps APP-3,APP-9
tasks update APP-12 --expect-version 5 --add-label needs-human
```

- The service assigns IDs. Creation defaults to `draft`. Set `--status todo`
  explicitly for ready work. Use `--body-file -` with stdin, for example a
  quoted shell heredoc, to avoid a temporary file.
- A status or label change can use the listed version. Before editing content
  based on an existing field, read the full task with `show`. Use its current
  version with `--expect-version`. A successful write returns the committed
  ID, status, version and event ID, so no confirming read is needed. Use the
  actual ID and version for each update, even if an example shows another one.
- `--labels` and `--deps` replace entire sets. Use `--add-label` or
  `--remove-label` to keep unrelated labels. `--clear-labels` and `--clear-deps`
  clear their sets. Preserve `needs-human` until the decision is resolved
  and removal is authorized. Keep status, labels, priority and dependencies
  in their structured fields.
- Dependencies require existing, acyclic, same-project IDs. Put reasons and
  unresolved references in notes. Complete prerequisites first. Setting
  `done` fails with exit 2 if any prerequisite is neither `done` nor `cancelled`.
  Only change rules when authorized. Use the rules version with
  `tasks rules set --body-file rules.md --expect-version N`.
- On a stale version (exit 4), the update made no change. Read the current
  record, reconcile the requested change with concurrent edits, and never
  blindly retry or force an overwrite.
- A lost remote reply can mean the write committed. Check `tasks remote pending`.
  For an authorized outstanding write, `tasks remote reconcile REQUEST_ID`
  resends the exact stored request to recover its receipt. Never submit a
  fresh mutation to find out what happened.
