# tasks-cli 0.2.0

Adds task attachments across the CLI, the server and the Windows viewer.

- Attach files and clipboard captures to tasks, then get or detach them. This
  works locally, through the Linux CLI's delegation to `tasks.exe`, and against
  a configured remote server with signed binary transfer.
- The viewer adds an Attachments tab with previews, paste, double-click to
  open and batch detach. It also adds button icons with visible keyboard focus,
  accessible transition animations, and steadier selection, status-bar and
  menu behavior.
- Clipboard enrichment also enriches bare numbers that continue a task-ID list.
- Optional crash reporting for the CLI, server and viewer. It stays off unless
  you turn it on; the viewer asks before sending a report.
- The CLI ends quietly when the program reading its output closes the pipe.

Upgrade notes:

- Attachments need project schema 9. Run `tasks migrate` on each existing
  backlog. It creates and verifies a backup before it upgrades.
- Remote access now uses protocol 2. Upgrade the server and every client
  together; a mismatched pair reports `client_upgrade_required` or
  `server_upgrade_required`.

Download the archive for your platform and `SHA256SUMS.txt`. Each archive
includes a quickstart, license and dependency notices. The Linux CLI is built
on Ubuntu 22.04 and requires glibc 2.35 or newer. The viewer ZIP includes its
matching CLI and Flutter runtime; Windows may also need the Microsoft x64
Visual C++ Redistributable linked in its quickstart.

macOS and other architectures have not been built or tested. Task assignment
is coordinated by the architect; there is no built-in assignee or task lease.

Start with the [installation guide](https://github.com/MaxLogic/tasks-cli/blob/main/installation.md)
and [architect walkthrough](https://github.com/MaxLogic/tasks-cli/blob/main/integration/architect-workflow.md).
