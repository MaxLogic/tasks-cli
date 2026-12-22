# History, attachments and cross-project commands

Use `tasks COMMAND --help` to confirm the installed client supports the
operation. Keep the same configured authority for discovery and writes.

## History and recovery

```text
tasks history APP-12 --limit 20 --format json
tasks history APP-12 --event 42
tasks compare APP-12 --from-event 42 --to-event 57
tasks show APP-12
tasks restore APP-12 --event 42 --expect-version 9 --fields body
```

Use event IDs from `history` for the source and comparison. Use the current
task version from `show` for the write guard. `compare` returns changed fields
with before and after values. Inspect the selected snapshot before recovery.
Omitting `--fields` replaces all six editable fields (`title`, `body`, `status`,
`priority`, `labels`, `deps`) and may reopen or complete a task. Select only
fields present in older snapshots. Legacy plain text is read-only. A changed
restore adds a normal update to history. Attachments stay intact.

## Attachments

`show` includes metadata. Page through `tasks attachment list APP-12` for
retained items. Retrieve the selected attachment and inspect its contents
before citing it as evidence.

```text
tasks attachment get APP-12 A1 --out saved.log
tasks attachment add APP-12 --expect-version 9 --file run.log
tasks attachment add APP-12 --expect-version 10 --file - --name notes.txt
tasks attachment add APP-12 --expect-version 11 --clipboard
tasks attachment detach APP-12 A1 --expect-version 12
```

`get` prints local paths. Omitting the attachment ID retrieves all retained
files. Only use `--overwrite` when replacement is authorized. Repeat `--file`
for a batch and provide `--name` for stdin. Read the clipboard only when
requested. Detach preserves bytes and audit history. Limits are 20 MiB stored
per file, 32 retained files and 50 MiB stored per task, and 1 GiB of unique
stored bytes per project. Use each returned version for the next write.
The example versions are illustrative.

## Projects and reports

```text
tasks projects
tasks projects APP
tasks report --hours 24 --limit 50 --changes-offset 0 --decisions-offset 0
```

The project directory includes archived projects. Resolve a code to check
the full name and identity before selecting another project. Run the report
without a project selector. Page the changes and pending decisions independently.
The hours filter applies to changes. Outstanding decisions can be older.
Include only authorized projects in shared output.

## Relationships and external references

```text
tasks links APP-12
tasks link APP-12 LIB-7 --kind relates
tasks link APP-12 https://tracker.example.org/browse/BUG-19 --kind issue
tasks link APP-12 https://ci.example.org/runs/891 --kind evidence
tasks unlink APP-12 8
```

Use qualified task IDs. A related task provides context and does not change
readiness. Use `--deps` for actual same-project prerequisites. An issue link
identifies the originating report. An evidence link points to a result such
as a test run or review. Check the content and revision before relying on it.
Never save credentials or temporary access tokens in links. Inspect the
current links to get the link ID before removing or opening one.

Open a URL only when requested. Select the client's browser and profile
explicitly. For example, use the browser profile directory for Edge or Chrome.

```text
tasks open-link APP-12 8 --browser edge --profile "Profile 2"
```

Firefox uses a profile name with `--browser firefox` or a container name with
`--browser firefox-container` and an installed `ext+container` handler.
Confirm ambiguous profiles. Never fall back to another client's session.
