# Try tasks-cli

The CLI connects to a Tasks server over HTTPS. Ask its administrator to
enroll this installation. You need the server URL, server UUID and a new
credential ID. Keep the signing key private.

On Windows x64, copy `tasks.exe` to a directory on your user PATH. Open a new
terminal and run `tasks --version`. On Linux x64, copy `tasks` to
`$HOME/.local/bin/tasks`, run `chmod +x "$HOME/.local/bin/tasks"`, and ensure
that directory is on PATH. Inspect an existing symlink before replacing it.
The Linux binary is built on Ubuntu 22.04 and requires glibc 2.35 or newer.

## Enroll this installation

Generate a new key in a private directory. Give the administrator the public
JSON printed by the first command. Keep `signing-key.pem` on this machine.
Replace the example paths and IDs before running the remaining commands.

```text
tasks remote keygen --directory <absolute-new-key-directory>
tasks remote configure --server-url https://tasks.example.org --server-id <server-uuid> --credential-id <credential-uuid> --credential-file <absolute-path-to-signing-key.pem>
tasks projects
```

Enroll Windows and WSL separately. A project with a valid `.tasks.json`
already points to a backlog. Run `tasks list` from its checkout.

## Create a new project

For a new backlog, choose an existing directory and an unused project key.
Create `notes.md` with the task's scope and acceptance criteria.

```text
tasks init --root <absolute-project-directory> --key APP
cd <absolute-project-directory>
tasks create --title "Write release notes" --body-file notes.md --status todo
tasks list
tasks show APP-1
```

Commit `.tasks.json` if the project shares that identity in Git. Keep private
keys, client profiles and pending requests outside Git. If a write loses its
response, run `tasks remote pending` and `tasks remote reconcile REQUEST_UUID`
from the same client before attempting another change.

For installation and enrollment, see
https://github.com/MaxLogic/tasks-cli/blob/main/installation.md.
The MIT license and dependency notices are included in this archive.
