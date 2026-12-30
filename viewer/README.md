# Tasks Viewer

The Windows viewer runs `tasks.exe` for every read and edit. The CLI connects
to a Tasks server over HTTPS. [Enroll the CLI](../docs/postgresql.md#first-installation)
before opening the viewer. The viewer checks the server profile and looks
for pending changes at startup.

Task edits use `viewer update` with the displayed version. Project archive
dates and statistics come from PostgreSQL. The CLI keeps its client profile,
workspace bindings and pending requests on this computer.

## Requirements

- Windows 11 x64.
- No Flutter/Dart SDK on the user's machine. The packaged bundle in
  `target/viewer-release/` contains the release engine and the matching CLI.
- NVDA is the tested screen reader. Flutter semantics are exposed through the
  native Windows accessibility bridge; the viewer also supports keyboard use.

## Bundle layout

`pwsh -NoProfile -File viewer/tool/package.ps1` writes:

| Path | Contents |
| --- | --- |
| `tasks_viewer.exe` | Flutter release executable |
| `tasks.exe` | Matching CLI build for the same commit |
| `data/` | Engine, ICU data, Flutter assets, bundled announcement clips |
| `bundle-metadata.json` | Source commit, dirty flag, executable and asset hashes |
| `SHA256SUMS.txt` | SHA-256 of every packaged file |

Copy the whole directory. The bundle is portable: it never writes next to
itself except through the Windows startup shortcut described below.

## Launching and configuration

Run `tasks_viewer.exe`. Optional arguments override saved settings for that
launch:

| Argument | Meaning |
| --- | --- |
| `--data-root <absolute path>` | Enrolled client directory containing `client.toml` |
| `--tasks-exe <absolute path>` | CLI executable to use |
| `--settings-root <absolute path>` | Directory for `viewer-settings.json` and `recovery-drafts.json` |
| `--startup` | Auto-start launch; honours a saved `start_with_windows: false` and exits before opening a window |
| `--test-mode` | Test harness only: disables startup registration and window-manager probing |

The CLI is resolved in this order: `--tasks-exe`, the saved absolute path,
then `tasks.exe` beside the viewer executable. A different `tasks.exe` on
`PATH` is never selected silently. The viewer probes `viewer info` before
querying; if the executable is missing or incompatible it shows a persistent
setup error, disables data actions, and keeps Settings and Hotkey help usable.

Settings default to `%LOCALAPPDATA%\MaxLogic\tasks-viewer`, separate from the
client directory. Test harnesses pass all three paths plus `--test-mode`.

Settings pane:

- CLI path with Browse and Test connection.
- Data root with Browse.
- Theme (Follow Windows, light, dark, high contrast light, high contrast dark)
  and text size (100 %, 125 %, 150 %, 175 %, 200 %).
- Pane widths for Projects, Tasks and Details, plus Reset layout.
- Start with Windows.
- Announcement mode and Bella volume, with Test voice.

Changes apply when Settings is saved. Cancel leaves the stored document
untouched.

## Window and Windows startup

Every normal launch opens maximized on the last-used monitor when it is still
connected, otherwise the primary monitor; the client area fills the working
area without covering the taskbar. Restore, Minimize and Maximize stay
available, and a saved restored size is clamped back onto a connected monitor
after a resolution or topology change.

`start_with_windows` defaults to true. On the first normal packaged-release
launch the viewer creates one application-owned shortcut named
`MaxLogic Tasks Viewer.lnk` in the current user's Startup folder that targets
this executable with `--startup` and the explicit data, settings and CLI
paths. Saving Settings with the checkbox cleared removes only that owned
shortcut and later launches do not recreate it. A shortcut that points
elsewhere is reported as a conflict instead of being overwritten. If Windows
startup policy or Task Manager disables the app, the effective disabled state
and instructions are shown and nothing is re-enabled automatically. Moving
the bundle re-registers it on the next normal launch, which never promises
that a deleted path will still start.

One instance runs per Windows user and settings root; a second launch
activates the existing window instead of starting a second editor.

## Hotkey help

The toolbar keeps a permanent **Hotkey help (F10)** button next to Settings in
every layout, including empty and connection-error states. The dialog is
searchable, groups bindings by Global, Projects, Tasks, Task details, Editor
and Dialogs, and reports which context was active before opening. Its content
is generated from the same command registry the controls use. Closing it
restores focus to the control that opened it, and opening help from another
modal returns focus to that modal.

Global bindings:

| Key | Action |
| --- | --- |
| `F1` | Select the Projects region and focus its selected row |
| `F2` | Select the Tasks region and focus its selected row |
| `F3` | Reveal and focus the task description/body, including the editable draft body |
| `F4` | Edit the selected task |
| `F5` | Refresh the workspace, preserving draft and focus |
| `Ctrl+R` | Cross-project report |
| `F6` / `Shift+F6` | Next/previous region: Projects, Tasks, Task details, Status |
| `F10` | Hotkey help |
| `Ctrl+F` | Focus the text filter of the focused Projects/Tasks region, otherwise the last focused list |
| `Ctrl+H` | Find in body (literal text, Next/Previous, match count) |
| `Ctrl+C` | In the task body reader: copy selected text, or the full body when nothing is selected; preserve stored line endings |
| `Ctrl+D` | Mark the selected task done, using the dirty-draft guard when needed |
| `Ctrl+E` | Enrich the clipboard, only while the Projects list itself has focus |
| `Ctrl+V` | While the Projects or Tasks list itself has focus: replace that list's search with the trimmed clipboard text and apply it; focus stays in the list |
| `Ctrl+S` | Save the active editor |
| `Ctrl+,` | Settings |
| `Alt+Left` | Back from a dependency detail or a reduced-layout child pane |
| `Escape` | Close the active popup or dialog; no destructive action on its own |

Plain `Ctrl+E` outside the Projects list, and `Ctrl+V` outside a focused list,
keep the focused control's normal behaviour (a search field pastes as usual). Every other native text-editing key stays with the field, including
AltGr combinations; F1/F2/F3, F4, F5, F6, F10, Ctrl+S, Ctrl+H and Ctrl+, keep
their documented meaning while a text field has focus. Press F10 for the full
scoped list, including the per-region `Alt` access keys.

In the Projects search field, `|` separates alternatives: `delphiai|semantic`
matches DelphiAiKit and delphi-semantics. Spaces around alternatives and empty
alternatives are ignored; an input containing only pipes matches nothing.
The current project-state filter still applies.

In the Tasks search field, a number such as `123` searches for that exact ticket
using the selected project's prefix (`T-123` or `KEY-123`). Leading zeros and
surrounding spaces are accepted. Other input searches titles and bodies as before.
The current scope and filters still apply.

## Announcements

- **Bella** plays the bundled static clips for fixed outcomes (loading, no
  matches, draft restored, save acknowledged, clipboard results and so on) at
  the configured volume.
- **NVDA only** leaves those fixed outcomes to NVDA and never plays audio.
- **Off** disables both clip playback and app-generated speech.

Dynamic text such as task titles, counts and error prose is exposed through
the semantic tree, never a generated clip. Off suppresses app-generated live
announcements, not NVDA's ordinary navigation of controls. The clips are
bundled, so playback needs no network access and no credentials. Their
provenance manifest travels with them in
`data/flutter_assets/assets/announcements/manifest.json`; `catalog.json` and
the manifest are verified against the packaged clips at build time.

## Cross-project report

Press Ctrl+R or use **Cross-project report** on the toolbar. Alt+A lists
activity in the last 24 hours. Alt+D lists all outstanding human decisions,
including older tasks. Each list has its own **Previous page** and **Next
page** buttons. F5 reloads both from page one.

Use the arrow keys to select a row. Enter opens a read-only preview of
the current task, even when the row records an older change. Escape returns
to the report. Escape again returns to the workspace with any unsaved edit
intact. This view requires a CLI and server that support `tasks report`.

To work on a task, select its report row and press **Alt+O**. The viewer
checks the project and task IDs, opens the current task in **All tasks**
and focuses its row. This also works for a completed task or an archived
project. If the task changed while opening, refresh the report and try again.
Older servers without selection lookup still support the Enter preview.

Press **Ctrl+R**, then **Alt+B** to return. The viewer remembers one previous
location, including the project and task filters, sorting, selection and
focus. Opening another report task replaces that location. Both directions
ask about unsaved edits. Cancel keeps the draft open. A failed lookup leaves
the current workspace intact and lets you retry from the report.
If the original task no longer matches your filters, Return keeps its
current details visible and explains why the row is missing. A temporary
visit leaves the other project's remembered filters intact. Changes to
task filters, sort order and selection during a visit last only for that
visit. Edits you save to a task persist as usual.

## Compare and restore task history

In Task details, press Alt+V to focus History. Rows include the fields that
changed. Press Enter to open an event, then Alt+E to read its snapshot or
Alt+B to compare it. The comparison starts with the current task. Choose
another loaded event in **Compare with** to inspect two historical versions.
Load more events from History first if needed.

To recover an earlier description, compare that event with the current task,
check **Restore Body** and choose **Review in editor**. Ctrl+S saves all
selected changes together against the version you reviewed. Cancel leaves
the backlog unchanged. Attachments are for comparison only. Legacy text
snapshots remain readable.

## Drafts, conflicts and recovery

An editor draft is written under the settings root and keyed by store
identity, project UUID and task ID. Leaving a dirty editor asks whether to
save, keep the draft or discard it; a crash or restart offers the stored draft
back. Settings and the draft index are written atomically by creating a
temporary file and renaming it into place. A settings file that cannot be
parsed is moved aside as `viewer-settings.corrupt-<timestamp>.json` and the
viewer starts from defaults instead of discarding it silently.

Saving is version-checked. A conflicting write from another process keeps the
typed values, reports the conflict and offers to reload the current task; the
viewer never retries a conflicting write by itself. After a lost response,
**Check pending change** checks the original receipt. Keep the client
directory and signing key available. Drafts survive service failures and
restarts. If no client directory is configured, choose one in Settings.

## Keeping your place

When you sort, filter or refresh either list, the viewer asks for the page
containing the selected ID. If the ID still matches, the highlight follows it.
Keyboard focus follows the row only when you were already in that list.
If a filter hides a task you are editing, your draft stays open.

Upgrade the server first, then the viewer and its bundled CLI. No schema
change is required. With an older server the viewer searches a limited
number of pages and can leave a distant selection outside the loaded rows.

For protocol clients, `viewer info` advertises `selection_lookup: true`.
Send `locate_id` with `viewer tasks` (positive project-local number) or
`viewer projects` (UUID). For example, a response with
`"location":{"id":399,"index":1299}` starts at offset 1200 with a limit of 100.
The zero-based index applies to that snapshot and sort order. A null index
means the ID is absent from the filtered result. The server then returns
the requested fallback page, clamped to the last available page. Omit
`locate_id` for ordinary offset paging under the same token.

## Statistics shown for a project

PostgreSQL computes statistics for the requested projects. The CLI combines
these values with the paths bound on this machine. A stale snapshot requires
a refresh.

| Field | Meaning |
| --- | --- |
| `total` | All stored tasks, including cancelled |
| `open` | draft, todo, in-progress, to-verify and blocked |
| `blocked` | Explicit blocked status; waiting on a dependency alone does not count |
| `done` / `cancelled` | Counts of those exact statuses |
| Started | `MIN(created_ms)`, shown as "Started (first recorded task)" |
| Last write | `MAX(updated_ms)`, excluding rules and viewer settings |
| Progress | `100 * done / (total - cancelled)`; "Not applicable" when no non-cancelled task exists |

## Building and verifying from source

Pinned toolchain: Flutter 3.50.2 stable with Dart 3.14.2 on Windows x64
(`viewer/pubspec.lock` is committed). The Windows host that produced the
current evidence also runs Rust 1.100.1.

The committed screenshot fixtures use Windows Segoe UI fonts and the Warsaw
timezone (`Central European Standard Time`, including its daylight-saving
rules). Windows 11 is the default baseline. CI selects the reviewed Server 2022
references with `-GoldenBaseline windows-server-2022` in the verifier and sets
the zone on its disposable runner. Direct Flutter tests select that baseline
with `--dart-define=TASKS_VIEWER_GOLDEN_BASELINE=windows-server-2022`.
Both sets use exact pixel comparison; failures retain image diffs.

From `viewer/`:

```text
flutter pub get
dart format --output=none --set-exit-if-changed lib test integration_test
flutter analyze --fatal-infos
flutter test --exclude-tags=seededViewer --reporter expanded
flutter build windows --release
```

`test/accessibility/rendered_semantics_audit_test.dart` combines Flutter's
`labeledTapTargetGuideline` with a rendered-tree audit for unnamed or
inoperable controls. It covers the default populated workspace, first-load,
expanded-dropdown, disabled-editor, Settings, Keyboard Help and first-load
error states. These headless checks verify the semantics Flutter produces.
They do not replace the Windows and NVDA walkthroughs required by V10 for
actual speech, focus order and native bridge behavior.

The full verification and measurement scripts require `TASKS_TEST_PG_CONFIG`
pointing to the private connection file for a dedicated PostgreSQL 19 test
database. [The test helper](../docs/postgresql.md#testing) can also create a
temporary cluster for each run. Run the scripts from the repository root.

```text
pwsh -NoProfile -File viewer/tool/verify-windows.ps1
pwsh -NoProfile -File viewer/tool/measure.ps1
pwsh -NoProfile -File viewer/tool/package.ps1
```

`verify-windows.ps1` builds the matching CLI, runs the headless Flutter and
integration suites, then opens the packaged release against a test server
to check its external Windows UI Automation tree. The UIA gate sends no
keyboard or pointer input and fails if the native project region or row is
missing. `-IncludeWindowedIntegration` separately opts into the Flutter
windowed test build. Hosted Server 2022 builds use `-SkipReleaseUia` and record
G11 as unavailable because that runtime exposes only a bare `FLUTTERVIEW`.
Before publication, run `release/verify-viewer.ps1 -BundleRoot <directory> -FixtureCli <test-hooks-exe>` on
Windows 11 against the downloaded candidate. See [release maintenance](../release/README.md).
`measure.ps1` seeds deterministic
projects with a recorded seed. It measures the optimized test-hooks CLI,
including process startup, loopback HTTPS, PostgreSQL and receipt
acknowledgement. It does not measure internet latency.
Each script retains logs under `viewer/target/evidence/viewer/<run-id>/` and
receives explicit temporary data and settings roots; none of them touch a real
backlog.
