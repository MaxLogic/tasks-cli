# Integration test helpers

Use `process::command` for synthetic subprocesses. It prevents console windows
from taking foreground focus on Windows. Give CLI commands an explicit temporary
`--data-root` and remove inherited routing variables when running locally.

## Hosted fixtures

Set `TASKS_TEST_PG_CONFIG` to a private connection file for a dedicated
PostgreSQL 19 test database. Run these tests with `--features server` and
`-- --ignored` on the named test executable. The [test helper](../../docs/postgresql.md#testing)
can create a temporary cluster. Run the full hosted suite with the explicit
exclusions in the [native workflow](../../.github/workflows/release.yml).
Never run the manual clipboard check without separate consent.

- `pg::Schema` creates and drops one random schema. A separate advisory lock
  serializes tests across processes in one database. Release a fixture before
  opening another in the same test. The server acquires its own writer lease.
- `hosted::Host` enrolls a synthetic client and starts the server behind a
  loopback HTTPS gateway. `remote_fixture::Fixture` exercises registration
  with independent clients. Neither uses production profiles.
- `temp::TempDir` reports deletion failures. Declare the directory after every
  field owning a file, connection or server. Rust drops fields in declaration
  order. Join workers, wait for any killed processes and release retained
  service handles before deleting the directory.

Build `tasks-test-fixture` and `tasks-perf-fixture` with
`--features server,test-hooks` in a separate target directory. Wait for
the readiness line on stdout. Close stdin and wait for a successful exit
before removing the client directory. The server releases its schema on exit.

Keep each target directory exclusive to its feature set. For nested hook
builds use `process::test_hooks_command` so Cargo cannot replace an outer
`CARGO_BIN_EXE_*` executable during a test.

`enrich_base.rs` is a frozen copy of `eligible` and `enrich_using` from commit
026a3fe (the pre-list enrichment). `tests/enrichment.rs` loads it with
`#[path]` as the oracle of its base differential. Never edit it.
