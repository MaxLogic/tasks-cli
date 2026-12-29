# Hosted tasks on PostgreSQL 19

A release client needs an enrolled HTTPS profile. A release server needs
PostgreSQL. Debug builds and isolated test fixtures retain the old SQLite
execution path for regression tests and offline conversion.

## Storage and service boundaries

Give the server its own database and a dedicated login with no cluster-level
privileges. Remove public database and schema access. Allow only this login
and database on a private application network. The current driver uses a
local socket or a private network without TLS. Never publish the database
port. Terminate client HTTPS at a trusted proxy that preserves signed requests.

Set `TASKS_PG_CONFIG` to an absolute, read-only file accessible only to the
service account. It contains a PostgreSQL connection string, for example
`host=db dbname=tasks user=tasks password=REPLACE_ME connect_timeout=5`.
Keep it out of images, command lines and client profiles. Use a supervisor
that restarts the server after a database outage. Only one authority may
hold the session advisory lock. The server requires PostgreSQL 19 or later.

PostgreSQL owns the project catalogue, tasks, dependencies, labels, history,
imports, attachments, request receipts, client credentials, replay protection
and cross-project links. Each project retains its UUID and task numbering.
Markdown bodies and rules use UTF-8 bytes because historical text can contain
NUL. The directory, report, relationships, project listings, history, cross-project
titles, and attachment downloads query PostgreSQL directly.

On each start, the server initializes a private, disposable working directory
under `--data-root` and materializes lean per-project SQLite working copies on
demand for task mutation validation. Cold and
append-only tables (attachment envelopes, imports, historical events, and
mutation receipts) stay in PostgreSQL rather than duplicating into ephemeral
storage, and idle project working copies are evicted LRU when total working-copy
size exceeds `TASKS_PROJECTION_MAX_MIB` (default 64 MiB). Use empty ephemeral
storage with space for active projects, indexes, temporary files and concurrent
operations. This is separate from the migration source. Never share this
directory or restore it as the authority. Do not edit the PostgreSQL tables
while the service runs.

Changed rows and the request receipt commit in one synchronous PostgreSQL
transaction before publication in the local working copy. A lost session or
uncertain commit requires a fresh process. Recover an interrupted request with
its existing ID. Deploy one server instance.

Allow three database connections for the server. One holds the authority lease
and serializes writes. Each active Markdown export opens a read-only connection,
imports a snapshot from the writer and fetches up to eight tasks at a time.
Writers can commit while the client reads. Exports share two transfer slots
with attachment uploads and downloads. A stalled stream closes after 15 seconds
without progress. The whole export has a five-minute deadline.

## First installation

Build the image from the repository Dockerfile or build the server binary
with `cargo build --release --locked --features server --bin tasks-server`.
Set the configuration file for each server command below. Run the following
only against an empty database. Keep admin commands offline.

```text
tasks-server --data-root /work admin init
tasks remote keygen --directory /private/client
tasks-server --data-root /work admin register --registration-file /private/public-registration.json
tasks-server --data-root /work serve --listen 0.0.0.0:8080
tasks remote configure --server-url https://tasks.example.org --server-id UUID --credential-id UUID --credential-file /private/client/signing-key.pem
tasks projects
```

Save only the public keygen JSON as the registration file. Keep the signing
key on its client. Use the actual server and credential UUIDs from the admin
output. Repeat enrollment per installation. To remove an installation, stop
the service and run `admin revoke CREDENTIAL_UUID` with the same configuration.

## Existing server

1. Rehearse on an isolated copy of a verified full backup and a fresh database.
   Check server identity, credentials, project counts, attachment reads,
   history, signed operations, duplicate requests and available working space.
2. Quiesce the service and its scheduled maintenance. Keep the original root
   unchanged, including WAL files. Copy it to a new offline staging directory.
3. Run `tasks-server --data-root /staging admin import-postgres`. It expects a
   schema 2 authority and schema 9 projects. The process checks database
   integrity and foreign keys, copies typed rows, and verifies row counts and
   length-delimited SHA-256 digests before committing. A second import refuses
   an existing schema. Search indexes are derived. Never import a live root.
4. Start the new image with a fresh work directory, the same HTTPS routes
   and the PostgreSQL configuration. Check signed reads before resuming writes.
   Existing clients retain their original profiles. Deploy new clients after
   the server. Replace file-based backup jobs with PostgreSQL dumps and test
   restore into an isolated cluster. Preserve pre-cutover SQLite backups.
5. Before any new writes, rollback can restore the old image, config and
   untouched files after stopping the candidate. Once writes resume, take a
   PostgreSQL dump first and reconcile differences before changing authority.
   Never fall back to a stale copy automatically.

### Upgrading an existing PostgreSQL authority

Stop the service and take a verified PostgreSQL dump. Use the same login,
database and schema as the service. Run the new binary offline before starting it.

```text
tasks-server --data-root /work admin migrate
```

This command acquires the service lease, checks the authority identity and
immutable ledgers, installs missing schema revisions in a transaction and
reports the server UUID and schema version. Confirm the UUID matches the
original. Repeating the command is safe. A server with a missing or newer
schema version refuses startup. Never initialize over an existing authority.

The first upgrade builds the task history index if needed. To shorten downtime
on large installations, the owner can build it ahead of time in the authority
schema, outside a transaction, and check that the resulting index is valid.

```sql
CREATE INDEX CONCURRENTLY IF NOT EXISTS task_events ON events(project_id,task_id,event_id);
```

## Testing

Use an isolated development login with schema creation rights. Point
`TASKS_TEST_PG_CONFIG` at a private test connection file, then run
`cargo test --locked --features server --test postgres_authority -- --ignored`.
The test creates a unique disposable schema, migrates synthetic projects,
uses the real HTTPS client and signed server, restarts, reconciles a lost
response, and removes only that schema.
