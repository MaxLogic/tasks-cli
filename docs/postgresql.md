# Hosted tasks on PostgreSQL 19

The server stores all projects in one PostgreSQL database. The CLI and the
Windows viewer need an enrolled HTTPS profile, including in debug builds.
There is no offline task database or import command.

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

The container runs as UID 10001 and can use a read-only root filesystem.
Mount the connection file read-only. Keep the server port on the private
proxy network. No `/data` volume or tmpfs is required. The CLI's
`--data-root` selects the client directory containing its profile, workspace
bindings and pending requests. Use a separate client directory and signing key
for each Windows, WSL or Linux installation.

PostgreSQL holds the server identity, credentials, replay protection, project
catalogue, task IDs, dependencies, labels, history, attachments, search index,
mutation receipts and cross-project links. Markdown and rules use UTF-8 bytes
to preserve embedded NULs. Leave the schema and data under server control.

The server checks versions and commits task changes, history and the request
receipt in one transaction. It retains terminal refusals too. If the session
closes or the commit result is unknown, the process must restart. Before
resending anything, run `tasks remote pending` and
`tasks remote reconcile REQUEST_UUID` from the original client directory.
In the viewer use **Check pending change**. Keep the pending files and the
original signing key until the outcome is confirmed. Never repeat an uncertain
write with a fresh ID.

Allow **four database connections** for one running server. One session
holds the authority lease and serializes writes, including nonce admission.
The server opens up to three read-only sessions on demand and reuses them.
Use direct connections to the same primary database and schema. Transaction
pooling cannot preserve the lease and session settings.

Each request reads one snapshot. A Markdown export imports its snapshot from
the writer and fetches up to eight tasks at a time. Writers can commit while
the client reads. Exports share two transfer slots with attachment uploads
and downloads. A stalled stream closes after 15 seconds without progress.
The whole export has a five-minute deadline. A request that waits ten seconds
for a read session receives a busy response.

## First installation

Build the image from the repository Dockerfile or build the server binary
with `cargo build --release --locked --features server --bin tasks-server`.
Set the configuration file for each server command below. Run the following
only against an empty database. Keep admin commands offline.

```text
tasks-server admin init
tasks remote keygen --directory /private/client
tasks-server admin register --registration-file /private/public-registration.json
tasks-server serve --listen 0.0.0.0:8080
tasks remote configure --server-url https://tasks.example.org --server-id UUID --credential-id UUID --credential-file /private/client/signing-key.pem
tasks projects
```

Run `tasks remote keygen` on the client. Give the administrator only its
public JSON output as the registration file. Check the actor and installation
fields before registering it. Run the server commands on the service host.
Once HTTPS is available, use the actual server and credential UUIDs from the
registration output in `tasks remote configure`. For a private CA, add
`--private-ca /absolute/path/to/ca.pem`. Keep the signing key on its client.
Repeat enrollment per installation. To remove an installation, stop the
service and run `tasks-server admin revoke CREDENTIAL_UUID`.

## Upgrade an existing PostgreSQL authority

1. Rehearse on an isolated restore first. Check disk space for the dump, the
   search index and PostgreSQL write-ahead logs. Record the current server UUID.
2. Pause clients, resolve pending writes and stop the old service. Take a final
   verified backup. Keep the previous image and configuration available.
3. Set `TASKS_PG_CONFIG` to the same database, login and schema. Run
   `tasks-server admin migrate` offline. **Never run `admin init` on an
   existing authority.** Migration takes the service lease, validates the
   identity and immutable ledgers, then installs missing schema revisions in a
   transaction. It builds indexes, backfills search documents and counts
   retained nonces. It installs the history comparison function without
   rewriting existing events. Repeating the command is safe.
4. Compare the reported UUID with the recorded value. Confirm it with
   `tasks-server admin info`. The server refuses a missing or incompatible
   schema version. Resolve any error before starting the new service.
5. Start one instance and verify a signed read from an enrolled client. Check
   history, attachments and search before allowing writes. Existing client
   profiles continue to use their original server and credential IDs.

The owner may prebuild the task history index in the authority schema to
reduce downtime. Run this outside a transaction and confirm the index is valid.

```sql
CREATE INDEX CONCURRENTLY IF NOT EXISTS task_events ON events(project_id,task_id,event_id);
```

## Backup and recovery

Use PostgreSQL 19 tools and restricted credentials. The example uses separate
libpq services for the source and an empty, isolated restore database. These
are administrator connection settings independent of `TASKS_PG_CONFIG`.

```text
pg_dump --format=custom --file=tasks.dump --dbname=service=tasks_backup
pg_restore --exit-on-error --single-transaction --no-owner --no-acl --dbname=service=tasks_restore tasks.dump
```

Restore as the intended schema owner. Protect the dump, recreate restricted
role grants, and configure a separate server for verification. A restore
retains the original identity, so isolate it from live clients. Verify the
server UUID, project counts, task versions, history, attachment contents and
receipts using a synthetic rehearsal or authorized checks. Test restores
regularly and use PostgreSQL continuous archiving when the recovery point
requires it.

Before new writes, rollback can use the pre-upgrade backup and matching
server. After writes resume, preserve the current database and reconcile
any later changes before switching authorities. Never serve a stale copy.

## Testing

For a disposable cluster, use the [release test helper](../release/with-postgres.py)
on Windows or a Linux host with local Docker. Use a separate Cargo target
directory for hook builds.

```text
python release/with-postgres.py cargo test --locked --features server --test postgres_authority -- --ignored
```

To use an existing dedicated test database, set `TASKS_TEST_PG_CONFIG` to
its private connection file instead and run the Cargo command directly.
Give the test login schema creation rights only in that database.
Each test uses a unique schema. The suite covers upgrades, signed HTTPS
operations, restarts, lost responses and cleanup. Never use a production
database for these checks.

### Rehearse a restore

Use the local Docker engine with its default context, Python 3 and OpenSSL
on the command path. The following commands build the release client and
server. Adjust the executable path for Windows or a custom Cargo target.

```sh
cargo build --locked --release --bin tasks
docker build -t tasks-server:rehearsal .
python release/verify-postgres.py --cli target/release/tasks --image tasks-server:rehearsal
```

The [restore check](../release/verify-postgres.py) creates its own network,
PostgreSQL 19 container, credentials and HTTPS gateway. It drops a committed
reply, restores a custom-format dump into a second database, reconciles the
original request, and checks the task, search results, history and downloaded
bytes. Both server runs have a read-only filesystem. The check removes its
containers, network and temporary credentials on exit.

### Compare release builds

Run the [signed workload](../benches/postgres.rs) from Linux for process
memory readings. Use a dedicated test database with `fsync`,
`synchronous_commit` and `full_page_writes` enabled. To compare against the
previous implementation, build `tasks-server` from commit `03b1f6a` with
`cargo build --release --locked --features server --bin tasks-server` in a
separate checkout and keep its executable outside the current target folder.

```sh
export TASKS_TEST_PG_CONFIG=/absolute/path/to/test-only.cfg
export TASKS_BENCH_REFERENCE=/absolute/path/to/previous/tasks-server
export MALLOC_ARENA_MAX=2
cargo bench --locked --features server --bench postgres
```

Omit `TASKS_BENCH_REFERENCE` to measure the current build alone. Each run
seeds a new schema with 50 projects and 5,000 tasks. It times signed requests
on loopback, checks responses and receipt counts, then starts seven list
requests alongside a 19 MiB download and again alongside a page of 100
revisions with 1 MiB bodies. Compare the same host, PostgreSQL settings and
storage across several runs. Report migration time separately from startup.

To check how much memory the server retains after repeated transfers, append
`-- --repeat-downloads` to the benchmark command. This runs 100 downloads
and 700 overlapping lists. Compare `RssAnon` in the `after` and `download`
lines on Linux. It includes process memory outside the Rust heap.

The [viewer measurements](../viewer/tool/measure.ps1) include CLI startup
and larger catalogues.
