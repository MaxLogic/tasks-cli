# tasks-cli

A shared task backlog for people and coding agents. The Rust CLI and the
[Windows viewer](viewer/README.md) use the same HTTPS server. PostgreSQL 19
stores every project, including its task history, attachments and write receipts.

Each project has its own task numbers. A small `.tasks.json` file selects the
same backlog across branches, worktrees and machines. If two people edit the
same task, the second writer sees a version conflict and can inspect the first
change before deciding what to keep.

The CLI records work. It never runs task bodies or assigns workers. See the
[agent workflow](integration/README.md) for using it with coding agents.

## Connect to a server

1. [Install the CLI](installation.md) on Windows or Linux x64. The Windows 11
   viewer comes with a matching CLI. Keep its package together.
2. [Enroll this installation](docs/postgresql.md#first-installation). Generate a
   signing key with `tasks remote keygen`, give the administrator only the public
   registration JSON, then use `tasks remote configure` with the HTTPS URL,
   server UUID, credential UUID and the path to your private key. Enroll Windows
   and WSL separately.
3. Run `tasks projects` to check the connection. It lists the server's projects,
   including archived ones. An empty list is normal on a new server.

If you run the service, follow the [PostgreSQL 19 setup guide](docs/postgresql.md).
For an existing database, follow the [upgrade procedure](docs/postgresql.md#upgrade-an-existing-postgresql-authority).
Use `tasks-server admin init` only for an empty database.

## Open an existing project

In a checkout with a [project identity file](docs/project-identities.md), run
`tasks list`. Otherwise, look up the project key, verify the name and UUID,
then bind the current directory. Replace `UUID` with the value you verified.

```text
tasks projects APP
tasks bind --root . --project UUID
tasks list
```

The CLI checks `--project` first, then `TASKS_PROJECT`, the nearest
`.tasks.json` in the current directory or its parents, and finally the longest
matching directory binding. An unknown directory never creates a project.

## Try a new backlog

Start in an empty directory on an enrolled client. Choose an unused key such as
`APP` (2 to 6 letters or digits, starting with a letter). Make two UTF-8 files.
In `notes.md`, write "List the changes since the last tag." In `tag.md`, write
"Tag the commit after the notes are ready."

```text
tasks init --root . --key APP
tasks create --title "Write release notes" --body-file notes.md --status todo
tasks create --title "Tag the release" --body-file tag.md --status todo --deps APP-1
tasks list
```

Only the first task is ready.

```text
APP-001	P2	todo	v1	Write release notes
has_more: false
```

Use `tasks show APP-2 --rules` to see the second task's full text, its
prerequisite and the shared project rules. Finish the first task and list
the work again.

```text
tasks update APP-1 --expect-version 1 --status done
tasks list
```

The update returns version 2 for `APP-001`. The list now shows `APP-002`.
The CLI accepts `APP-1`, `app-001`, `1` and `T-1` for the first task in this
project. Use the actual IDs and versions your commands return.

## Find work

`tasks create` defaults to `draft`. Use `--status todo` to put work in the
queue. Priority runs from P0 (highest) to P3 and defaults to P2.

- `tasks list` shows `todo` and `in-progress` tasks in priority and ID order.
  Every prerequisite must be `done` or `to-verify`. The `needs-human` label
  keeps a task out of this list. Marking work `in-progress` takes no lock.
- `tasks list --open` also shows drafts, blocked work and tasks awaiting
  verification. Use `--needs-human` to find decisions or `--status blocked`
  to select a single state regardless of readiness.
- `tasks unlocks` ranks prerequisites by how many tasks would become runnable.
  A task in `to-verify` lets dependent work start. To mark a task `done`, each
  prerequisite must be `done` or `cancelled`.

### Search titles and bodies

```text
tasks search "release notes"
tasks search "notes release" --ranked
tasks search "rel not" --ranked --prefix
```

The first query matches a literal substring, ignoring ASCII case. Spaces and
punctuation count. The other two use PostgreSQL full-text search. Every term
must match, in any order, and title matches carry more weight. Punctuation
separates words. With `--prefix`, each term can match the beginning of a word.
The ranked query accepts up to 64 whitespace-separated terms and 4,096 bytes.
For a long identifier of 2,047 bytes or more, use literal search.

Use `--label` to filter a list or either kind of search. Pages default to 20
rows and accept `--limit` from 1 to 100. When `has_more` is true, pass
`next_after` unchanged to `--after` for lists, literal search and history.
Use `next_offset` with `--offset` for ranked search and `unlocks`.

### Across projects

```text
tasks report --hours 24 --limit 50 --format json
tasks link APP-2 https://tracker.example.org/browse/BUG-19 --kind issue
tasks links APP-2
```

The report includes recent changes and all outstanding human decisions. Only
changes use the time window. Page the sections independently with
`--changes-offset` and `--decisions-offset`.

Use `tasks link APP-2 LIB-7` to relate tasks across projects. Links leave
readiness unchanged. Blocking dependencies stay within one project. For a test
result or review URL, use `--kind evidence`. Keep credentials and temporary
tokens out of URLs. Use the link ID from `tasks links` with `tasks open-link`
or `tasks unlink`. Opening a link requires a browser and profile.

To annotate references in a text file, run `tasks enrich --file response.txt`.
For example, `APP-001` becomes `APP-001 (Write release notes)` in the output.
The source file and tasks stay unchanged.

## Inspect and restore changes

```text
tasks show APP-1 --format json
tasks history APP-1 --format json
```

Use `data.version` from `show` for the next update. Each history entry has an
event ID, a resulting version and the fields that changed. Use the event IDs
for comparison and restore. For example, if creation produced event 1 and
completion produced event 3, inspect the difference before restoring the title
and body.

```text
tasks compare APP-1 --from-event 1 --to-event 3
tasks restore APP-1 --event 1 --expect-version 2 --fields title,body
```

In this example only the status changed, so restoring the title and body leaves
version 2 intact. Omitting `--fields` also restores status, priority, labels and
dependencies, which can reopen a task. A change appends a new version.
Attachments, project rules and previous events stay intact. Current validation
rules apply. Legacy text events are read-only.

Titles can contain up to 500 characters. The body limit is 1 MiB and the
project rules limit is 256 KiB. Use `--body-file -` to read UTF-8 from stdin.

### Attach files

```text
tasks attachment add APP-2 --expect-version 1 --file notes.md
tasks attachment list APP-2
tasks attachment get APP-2 A1 --out saved.md
```

Adding or detaching files checks the task version and records an event.
A download verifies the size and SHA-256 digest and prints the saved path.
Each file can be up to 256 MiB before compression and 20 MiB after compression.
A task can have up to 32 active attachments totaling 50 MiB of stored data.
The project limit is 1 GiB of unique stored bytes, including files retained
only in history.

## Check a connection

Run `tasks remote doctor` with the same profile as the failing command.
Use `tasks --format json remote doctor` in a script. It checks enrollment,
certificate trust, server identity, readiness and protocol compatibility.
It counts pending request files without opening their contents or resending
a write. The count can change while another command is running.

DNS, TCP and TLS timings come from a connection that sends no HTTP request.
The signed check measures one `GET /v1/info` over a new connection, including
connection setup and the reply. The server records its normal replay nonce.
No task data is requested. The timing connection gets up to 250 ms to
close within its connection deadline. This counts toward total time,
which excludes process startup.

A failed check exits with code 5. JSON errors on stderr include
`error.stage`, recovery guidance and the available `data.timings_ms`.
Keep the original profile and pending files while resolving a failure.

## Recover a write

**Version conflict (exit 4).** The stale update made no change. Read the task
again, compare it with your intended edit and use the new version if the edit
still applies.

**Lost reply.** The server may already have committed the change. Keep the
original client profile, signing key and pending files. Run the first command,
then use the pending request's UUID in the second.

```text
tasks remote pending
tasks remote reconcile REQUEST_UUID
```

Reconciliation resends the exact stored request so the server can return its
original receipt. A fresh request ID can duplicate the change. In the viewer,
use **Check pending change**.

The client needs the server online. `--data-root` selects a profile directory
for credentials, bindings and pending requests. It defaults to
`%LOCALAPPDATA%\MaxLogic\tasks-cli` on Windows and
`$XDG_DATA_HOME/MaxLogic/tasks-cli` (usually `~/.local/share/MaxLogic/tasks-cli`)
on Linux.

## Scripts and exit codes

Use `--format json` for machine-readable task results. The CLI writes a
one-line JSON object with `schema_version`, `project_id` and `data` for a task
query. Check the exit code before reading the result.

| Code | Meaning |
| --- | --- |
| 0 | Success, including an empty list |
| 2 | Usage, validation or response limit error |
| 3 | Project or task not found |
| 4 | Version conflict, stale snapshot or another conflict |
| 5 | Busy service, timeout, protocol mismatch or remote service failure |
| 6 | I/O, configuration or storage error |

Run `tasks --help` or `tasks COMMAND --help` for the full option list.

## Export and backup

`tasks export --out backlog.md` writes a Markdown snapshot to a new file.
It includes attachment metadata and omits the file contents. For disaster
recovery, take a PostgreSQL dump and [test the restore](docs/postgresql.md#backup-and-recovery)
in an isolated database. Keep restored servers away from live clients because
they retain the original server identity.

## Build and test

Install rustup and the [native build tools](installation.md#build-the-cli).
The repository pins Rust in `rust-toolchain.toml`.

```text
cargo fmt --check
cargo clippy --locked --all-targets --features server
cargo test --locked
cargo test --locked --features server
cargo build --release --locked --bin tasks --target-dir target/public-build
cargo build --release --locked --features server --bin tasks-server --target-dir target/public-build
```

Run the [hosted tests](docs/postgresql.md#testing) separately on an isolated
PostgreSQL 19 database. They exercise signed requests, upgrades, concurrent
edits and recovery. See [release maintenance](release/README.md) for native
Windows and Linux builds, viewer checks and packaging.

## License

The source is licensed under [MIT](LICENSE). Dependencies and bundled audio
keep their own terms. The viewer assets include audio provenance.
