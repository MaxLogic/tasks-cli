# tasks-cli 0.2.0

The server now uses PostgreSQL 19 for all task data, history, attachments
and search. Windows, Linux and WSL clients connect over HTTPS.

- Attach files and clipboard captures to tasks, retrieve them or detach
  them. Transfers are signed.
- Ranked search gives titles more weight. Token boundaries and result order
  may change. Literal substring search remains available.
- The viewer adds an Attachments tab with previews, paste, double-click to
  open and batch detach. It also adds button icons with visible keyboard focus,
  accessible transition animations, and steadier selection, status-bar and
  menu behavior.
- Clipboard enrichment also enriches bare numbers that continue a task-ID list.
- Optional crash reporting for the CLI, server and viewer. It stays off unless
  you turn it on; the viewer asks before sending a report.
- The CLI ends quietly when the program reading its output closes the pipe.

## Upgrade

- Back up PostgreSQL and test a restore. Stop the service and run
  `tasks-server admin migrate` with the existing `TASKS_PG_CONFIG` before
  starting this server. Follow the [upgrade instructions](https://github.com/MaxLogic/tasks-cli/blob/main/docs/postgresql.md).
- Remove the old server `--data-root` arguments. The server requires no
  writable project directory. Standalone commands and conversion tools have
  been retired. Enroll each client installation separately.
- Retain existing client profiles and keys. Resolve pending writes using
  the original request IDs. Check the server and client protocol versions
  if either reports `client_upgrade_required` or `server_upgrade_required`.

Download the archive for your platform and `SHA256SUMS.txt`. Each archive
includes a quickstart, license and dependency notices. The Linux CLI is built
on Ubuntu 22.04 and requires glibc 2.35 or newer. The viewer ZIP includes its
matching CLI and Flutter runtime; Windows may also need the Microsoft x64
Visual C++ Redistributable linked in its quickstart.

macOS and other architectures have not been built or tested. Task assignment
is coordinated by the architect; there is no built-in assignee or task lease.

Start with the [installation guide](https://github.com/MaxLogic/tasks-cli/blob/main/installation.md)
and [architect walkthrough](https://github.com/MaxLogic/tasks-cli/blob/main/integration/architect-workflow.md).
