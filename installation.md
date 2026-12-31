# Install and try tasks-cli

The CLI and viewer require an enrolled HTTPS profile. See
[PostgreSQL server setup and enrollment](docs/postgresql.md).

Download portable archives from [GitHub Releases](https://github.com/MaxLogic/tasks-cli/releases/latest).
The downloaded CLI needs no Rust SDK.

## Download and install

Choose the archive for your platform:

| Archive | Contents |
| --- | --- |
| `tasks-cli-<version>-windows-x86_64.zip` | Windows x64 CLI, quickstart, license and dependency notices |
| `tasks-cli-<version>-linux-x86_64.tar.gz` | Linux x64 CLI, built on Ubuntu 22.04 with glibc 2.35 |
| `tasks-viewer-<version>-windows-x86_64.zip` | Windows viewer, matching CLI, Flutter runtime, assets and notices |

Also download `SHA256SUMS.txt`. Before extraction, check the archive's SHA-256
against the manifest. On Windows, use `Get-FileHash <archive> -Algorithm SHA256`
and compare the complete hash with its filename's line. On Linux, run
`sha256sum --ignore-missing --check SHA256SUMS.txt` from the download directory;
confirm it reports `OK` for the archive you downloaded.

On Windows, extract the CLI ZIP and copy `tasks.exe` into a directory on your
user PATH. On Linux, extract the tarball and copy `tasks` into `$HOME/.local/bin`,
which must be on PATH. Inspect any existing symlink before replacing it.
Open a new terminal and run `tasks --version`.

For the viewer, keep the entire extracted directory together and run
`tasks_viewer.exe`. No SDK is needed. If Windows reports a missing Visual C++
runtime DLL, install the [Microsoft x64 Visual C++ Redistributable](https://aka.ms/vs/17/release/vc_redist.x64.exe).
The viewer enables Start with Windows on its first normal launch; turn it off
in Settings if you only want to try it. Client profiles, pending requests and
viewer settings live outside the extracted directory.

The packages include `QUICKSTART.md`, `release-metadata.json`, dependency notices
and hashes of their individual files. Updates are manual: close any running
viewer, extract the new package and replace your CLI or launch the new viewer
bundle. Keep the client directory and signing key. See [the first-run example](#first-run)
or the [worktree walkthrough](integration/architect-workflow.md).

## Supported targets

| Component | Verified target | Other platforms |
| --- | --- | --- |
| CLI | Windows x64; native Linux x64 on Ubuntu in WSL, separately enrolled | Other distributions need native verification. No macOS build or test has been run. |
| Viewer | Windows 11 x64, including owner-tested NVDA use | No Linux or macOS viewer build. |
| Server | Linux amd64 container | Other architectures are unverified. |

The Linux download is built natively on Ubuntu 22.04 and requires glibc 2.35
or newer; Alpine/musl is not supported by that binary. macOS is unverified
because the maintainer currently has no machine for it.

## Build the CLI

Install rustup and the native C build tools. On Windows, use the MSVC C++ build
tools and Windows SDK. On Ubuntu, install the distribution's C build toolchain.
The checkout pins Rust in `rust-toolchain.toml`; keep `Cargo.lock` intact.

Clone [the repository](https://github.com/MaxLogic/tasks-cli), then build from
its source directory on Windows:

```powershell
cargo build --release --locked --bin tasks --target-dir target/public-build
.\target\public-build\release\tasks.exe --version
```

Copy `tasks.exe` to a directory you own and add that directory to your user
PATH through Windows Environment Variables. Open a new terminal and check
`tasks --version`. Stop users of an existing executable before replacing it.
This build directory avoids replacing the maintainer's installed symlink target.

On native Linux, including Ubuntu in WSL:

```bash
cargo build --release --locked --bin tasks --target-dir "$HOME/.cache/tasks-cli-public-build"
"$HOME/.cache/tasks-cli-public-build/release/tasks" --version
```

Copy the resulting executable to a directory on your PATH, commonly
`$HOME/.local/bin`. If an existing `tasks` there is a symlink, choose a new
destination or inspect its target before replacing it. In WSL, keep both the
Cargo target directory and client profile on the Linux filesystem.

## First run

[Enroll the client](docs/postgresql.md#first-installation) and confirm that
`tasks projects` lists the expected server projects. For an existing backlog,
use its `.tasks.json` identity or bind its verified UUID with
`tasks bind --root <absolute-project-directory> --project <UUID>`.

To create a new backlog, choose an existing directory and a key such as `APP`. Create `notes.md`
inside that directory with the task's scope and acceptance criteria. Then run:

```text
tasks init --root <absolute-project-directory> --key APP
cd <absolute-project-directory>
tasks create --title "Write release notes" --body-file notes.md --status todo
tasks list
tasks show APP-1
```

Replace the bracketed path before running the commands. `init` creates the
project-root `.tasks.json`; commit that identity if the project uses Git and
keeps its identity public. Private-overlay projects can instead exclude a file
symlink to `.private/.tasks.json` or an ordinary copy. The target must be a valid
identity file of at most 4 KiB; dangling links fail closed. Monorepo subprojects
may have their own identities, with the nearest ancestor taking precedence.
Enroll each new machine with the existing server. A UUID alone grants no
access. Windows and WSL may have separate profiles for the same authority.

## Viewer and server

The Windows viewer ships as a whole directory, including its matching CLI,
Flutter runtime, assets and hash manifest. Copy the whole bundle and run
`tasks_viewer.exe`. Select your CLI/data root in Settings. Source packaging and
keyboard controls are described in [viewer/README.md](viewer/README.md).

To build the server, add `--features server --bin tasks-server` to a separate
`cargo build --release --locked` invocation with its own target directory.
Remote access requires enrollment and an online HTTPS gateway. It does not
provide an offline write queue.

## Release maintenance

The [native release workflow](release/README.md) runs the CLI gates on Windows
and Ubuntu, verifies the Windows viewer, and smoke-tests each archive after
extraction with an empty client directory. Successful version tags prepare draft archives
and SHA-256 checksums. The maintainer verifies the downloaded Windows viewer's
native accessibility tree before publishing through GitHub Releases. Workflow artifacts from branch
builds are for evaluation; use Release assets for public downloads.

Hosted tests do not replace a clean-machine trial or live NVDA/audio checks.
Those results must identify the tested release and remain separate from CI
results. Portable archives are the initial distribution format; there is no
installer or automatic updater.
