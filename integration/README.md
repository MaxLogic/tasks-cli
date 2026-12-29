# Using tasks with an agent

Install the [task-ledger skill](skills/task-ledger/SKILL.md) by placing the
entire `integration/skills/task-ledger/` directory in your agent's skill
directory. Include `references/` so the agent can look up recovery,
attachments, reports and links. Put `tasks` on PATH and configure project
access before using the skill. No other skill or MCP server is required.

The skill explains the CLI. Keep task templates, delegation, proof, review
and completion policies in your own workflow. Read project rules before
making changes. The CLI discovers the nearest `.tasks.json`. Treat exported
Markdown as a snapshot.

## Explicit project setup

Setup is a separate authorized operation. For an existing project, obtain and
verify its UUID from the existing tasks registry/CLI output. For a genuinely new
project, run authorized
`tasks init --root <absolute-project-root> --key KEY` and retain the
returned project UUID. Do not generate a UUID independently.

The command creates root `.tasks.json` with only
`{"project_id":"<returned-project-uuid>"}`, using lowercase canonical UUID
text. Follow the repository's policy for tracking or privately linking it.
The schema is [project-identity.schema.json](project-identity.schema.json).
The file contains identity only, never machine-specific database paths.
Review its changes like other project configuration. A copied UUID selects that
same backlog; forking a repository does not implicitly create a new project.

Git worktrees inherit the tracked identity. From any nested directory run:

```text
tasks --format json list --limit 30
```

The CLI validates the nearest identity and does not need a registry binding for
each worktree. An invalid nearer identity stops routing instead of falling back
to an outer project. Missing identity uses the existing registry binding only
for backward compatibility; migrated projects keep `.tasks.json` as their
portable identity.

Enroll Windows and WSL as separate clients on the same HTTPS server. Keep
each profile, signing key and pending requests on its own OS. See
[server setup and enrollment](../docs/postgresql.md).

## Verification

Build both hook-enabled executables into an isolated directory and run
the Git worktree tests against a temporary PostgreSQL 19 cluster.

```text
cargo build --locked --features server,test-hooks --bins --target-dir target/identity-tests
```

Set `CARGO_TARGET_DIR` to `target/identity-tests` in the same terminal. Use
`TASKS_TEST_EXE` to select a different CLI if needed. The test expects
`tasks-test-fixture` beside the CLI.

```text
python release/with-postgres.py python -B -m unittest discover -s integration/tests -v
```

Alternatively set `TASKS_TEST_PG_CONFIG` to a dedicated test database and run
the unittest command directly. Each case creates a new PostgreSQL schema,
a signed client and temporary Git files. The suite checks detached worktrees,
nested paths and invalid identities.

For a first run, see [installation](../installation.md) and the
[architect-led worktree example](architect-workflow.md). The architect owns
assignment and lifecycle transitions; workers return changes and evidence.
The CLI also works without installing any skills.
