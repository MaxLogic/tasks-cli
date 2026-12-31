#![cfg(feature = "server")]
//! Acceptance tests for the additive `tasks viewer` protocol
//! (`viewer/spec.md` sections 4, 7 and 11, slice 2).
//!
//! Every test runs the real `tasks` binary against an explicit unique
//! temporary data root; nothing here touches the real default store.

mod support;

use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use support::hosted::Host;
use tasks_cli::model::{Priority, TaskStatus};
use tasks_cli::registry;

use tempfile::TempDir;
use uuid::Uuid;

const EXIT_USAGE: i32 = 2;
const EXIT_NOT_FOUND: i32 = 3;
const EXIT_CONFLICT_OR_STALE: i32 = 4;
const EXIT_IO_OR_DATABASE: i32 = 6;
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn ok(&self) -> Value {
        assert_eq!(
            self.code, 0,
            "expected success, got exit {}: {}",
            self.code, self.stderr
        );
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {}", self.stdout))
    }

    fn data(&self) -> Value {
        self.ok()["data"].clone()
    }

    fn fails(&self, exit: i32, code: &str) -> Value {
        assert_eq!(
            self.code, exit,
            "expected exit {exit}, got {}: {}",
            self.code, self.stderr
        );
        assert!(
            self.stdout.trim().is_empty(),
            "a failed viewer command must not print a success document: {}",
            self.stdout
        );
        let value: Value = serde_json::from_str(&self.stderr).unwrap_or_else(|error| {
            panic!("stderr is not an error envelope ({error}): {}", self.stderr)
        });
        assert_eq!(value["schema_version"], 1);
        let error = &value["error"];
        assert_eq!(error["code"], code, "stderr: {}", self.stderr);
        assert!(
            error["message"]
                .as_str()
                .is_some_and(|text| !text.is_empty()),
            "error messages must be actionable: {}",
            self.stderr
        );
        error.clone()
    }

    fn fails_with_message(&self, exit: i32, code: &str, needle: &str) -> Value {
        let error = self.fails(exit, code);
        let message = error["message"].as_str().unwrap_or_default();
        assert!(
            message.contains(needle),
            "expected '{needle}' inside '{message}'"
        );
        error
    }
}

fn spawn(args: &[String], stdin: Option<&[u8]>) -> Run {
    let mut command = support::process::command(env!("CARGO_BIN_EXE_tasks"));
    command.args(args);
    let output: Output = match stdin {
        None => command.output().unwrap(),
        Some(bytes) => {
            command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = command.spawn().unwrap();
            child.stdin.as_mut().unwrap().write_all(bytes).unwrap();
            drop(child.stdin.take());
            child.wait_with_output().unwrap()
        }
    };
    Run {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// Global arguments for a JSON viewer call, before the command tail.
fn viewer_args(data_root: &Path, project: Option<&str>, tail: &[&str]) -> Vec<String> {
    let mut args = vec![
        "--data-root".to_string(),
        data_root.display().to_string(),
        "--format".to_string(),
        "json".to_string(),
    ];
    if let Some(project) = project {
        args.push("--project".to_string());
        args.push(project.to_string());
    }
    args.extend(tail.iter().map(|arg| arg.to_string()));
    args
}

fn request_path(data_root: &Path, name: &str) -> PathBuf {
    let dir = data_root.join("requests");
    fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn write_request(data_root: &Path, name: &str, document: &str) -> PathBuf {
    let path = request_path(data_root, name);
    fs::write(&path, document).unwrap();
    path
}

fn write_request_bytes(data_root: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = request_path(data_root, name);
    fs::write(&path, bytes).unwrap();
    path
}

fn bind_root(data_root: &Path, name: &str, project: &Uuid) -> PathBuf {
    let root = data_root.join("roots").join(name);
    fs::create_dir_all(&root).unwrap();
    registry::bind_remote_root(data_root, &root, project.to_string()).unwrap();
    root
}

fn ids(data: &Value) -> Vec<u64> {
    data["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_u64().unwrap())
        .collect()
}

fn project_ids(data: &Value) -> Vec<String> {
    data["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["project_id"].as_str().unwrap().to_string())
        .collect()
}

/// Sort one group of tied records the documented way: project UUID ascending.
fn tied(groups: Vec<Vec<String>>) -> Vec<String> {
    let mut out = Vec::new();
    for mut group in groups {
        group.sort();
        out.extend(group);
    }
    out
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// One project with its own temporary data root and database. The registry is
/// only needed for `viewer projects`, so `tasks`, `show` and `update` tests can
/// use `--project <uuid>` directly.
struct Project {
    host: Host,
    data_root: TempDir,
    id: Uuid,
}

impl Project {
    fn new() -> Self {
        let data_root = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let host = Host::new(data_root.path(), id);
        Self {
            host,
            data_root,
            id,
        }
    }

    fn id_text(&self) -> String {
        self.id.to_string()
    }

    fn conn(&self) -> postgres::Client {
        self.host.schema.connect()
    }

    fn run(&self, tail: &[&str]) -> Run {
        let args = viewer_args(self.data_root.path(), Some(&self.id_text()), tail);
        spawn(&args, None)
    }

    fn run_stdin(&self, tail: &[&str], stdin: &[u8]) -> Run {
        let args = viewer_args(self.data_root.path(), Some(&self.id_text()), tail);
        spawn(&args, Some(stdin))
    }

    /// Run a viewer command with a JSON document written to a file.
    fn viewer(&self, command: &str, document: Value) -> Run {
        if command == "update" {
            return update(self.data_root.path(), &self.id, document);
        }
        self.viewer_text(command, &document.to_string())
    }

    fn viewer_text(&self, command: &str, document: &str) -> Run {
        let name = format!("{command}-{}.json", Uuid::new_v4());
        let path = write_request(self.data_root.path(), &name, document);
        self.run(&["viewer", command, "--request-file", path.to_str().unwrap()])
    }

    fn tasks(&self, document: Value) -> Value {
        self.viewer("tasks", document).data()
    }

    fn ids(&self, document: Value) -> Vec<u64> {
        ids(&self.tasks(document))
    }

    fn add(
        &self,
        title: &str,
        status: TaskStatus,
        priority: Priority,
        labels: &[&str],
        deps: Vec<u64>,
    ) -> u64 {
        self.create(title, "body", status, priority, labels, deps)
    }

    fn add_body(&self, title: &str, body: &str, status: TaskStatus) -> u64 {
        self.create(title, body, status, Priority::P2, &[], Vec::new())
    }

    fn create(
        &self,
        title: &str,
        body: &str,
        status: TaskStatus,
        priority: Priority,
        labels: &[&str],
        deps: Vec<u64>,
    ) -> u64 {
        let path = write_request(self.data_root.path(), "body.md", body);
        let status = status.to_string();
        let priority = priority.to_string();
        let mut args = vec![
            "create",
            "--title",
            title,
            "--body-file",
            path.to_str().unwrap(),
            "--status",
            &status,
            "--priority",
            &priority,
        ];
        let labels = labels.join(",");
        let deps = deps
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        if !labels.is_empty() {
            args.extend_from_slice(&["--labels", &labels]);
        }
        if !deps.is_empty() {
            args.extend_from_slice(&["--deps", &deps]);
        }
        self.run(&args).data()["id"].as_u64().unwrap()
    }

    fn add_plain(&self, title: &str, status: TaskStatus) -> u64 {
        self.add(title, status, Priority::P2, &[], Vec::new())
    }
}

/// `viewer projects` never needs `--project`.
fn projects(data_root: &Path, document: Value) -> Run {
    let name = format!("projects-{}.json", Uuid::new_v4());
    let path = write_request(data_root, &name, &document.to_string());
    let args = viewer_args(
        data_root,
        None,
        &[
            "viewer",
            "projects",
            "--request-file",
            path.to_str().unwrap(),
        ],
    );
    spawn(&args, None)
}

fn inspect(data_root: &Path, project: &Uuid, document: Value) -> Run {
    let name = format!("tasks-{}.json", Uuid::new_v4());
    let path = write_request(data_root, &name, &document.to_string());
    let args = viewer_args(
        data_root,
        Some(&project.to_string()),
        &["viewer", "tasks", "--request-file", path.to_str().unwrap()],
    );
    spawn(&args, None)
}

fn update(data_root: &Path, project: &Uuid, mut document: Value) -> Run {
    let request_id = Uuid::new_v4();
    if let Some(fields) = document.as_object_mut() {
        fields.insert("request_id".into(), json!(request_id));
    }
    let name = format!("update-{}.json", Uuid::new_v4());
    let path = write_request(data_root, &name, &document.to_string());
    let args = viewer_args(
        data_root,
        Some(&project.to_string()),
        &["viewer", "update", "--request-file", path.to_str().unwrap()],
    );
    let result = spawn(&args, None);
    // The viewer acknowledges confirmed refusals as well as successes.
    let pending = tasks_cli::remote::pending::PendingStore::new(data_root).unwrap();
    if pending.list().unwrap().contains(&request_id) {
        let request = pending.load(request_id).unwrap();
        assert!(
            pending.confirmation(&request).unwrap().is_some(),
            "{}",
            result.stderr
        );
        spawn(
            &viewer_args(
                data_root,
                None,
                &["viewer", "acknowledge", &request_id.to_string()],
            ),
            None,
        )
        .ok();
    }
    result
}

/// Decode the documented `v1:` hex encoding to inspect the bound fields.
fn decode_token(token: &str) -> Value {
    let hex = token
        .strip_prefix("v1:")
        .unwrap_or_else(|| panic!("snapshot tokens use the v1 prefix: {token}"));
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    for index in 0..hex.len() / 2 {
        bytes.push(u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).unwrap());
    }
    serde_json::from_slice(&bytes).unwrap()
}

fn task_version(project: &Project, id: u64) -> u64 {
    project
        .conn()
        .query_one("SELECT version FROM tasks WHERE id=$1", &[&(id as i64)])
        .unwrap()
        .get::<_, i64>(0) as u64
}
fn task_title(project: &Project, id: u64) -> String {
    project
        .conn()
        .query_one("SELECT title FROM tasks WHERE id=$1", &[&(id as i64)])
        .unwrap()
        .get(0)
}
fn task_events(project: &Project, id: u64) -> u64 {
    project
        .conn()
        .query_one(
            "SELECT count(*) FROM events WHERE task_id=$1",
            &[&(id as i64)],
        )
        .unwrap()
        .get::<_, i64>(0) as u64
}
fn all_events(project: &Project) -> u64 {
    project
        .conn()
        .query_one("SELECT count(*) FROM events", &[])
        .unwrap()
        .get::<_, i64>(0) as u64
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn viewer_info_reports_hosted_protocol_and_limits() {
    let project = Project::new();
    let args = viewer_args(project.data_root.path(), None, &["viewer", "info"]);
    let run = spawn(&args, None);
    let envelope = run.ok();
    assert_eq!(envelope["schema_version"], 1);
    assert!(
        envelope["project_id"].is_null(),
        "info has no project context"
    );
    let data = &envelope["data"];
    assert_eq!(data["protocol_version"], 1);
    assert_eq!(
        data["operations"],
        json!([
            "info",
            "projects",
            "tasks",
            "show",
            "update",
            "archive",
            "attachment-add",
            "attachment-get",
            "attachment-detach",
            "attachment-clipboard"
        ])
    );
    assert_eq!(
        data["statuses"],
        json!([
            "draft",
            "todo",
            "in-progress",
            "to-verify",
            "blocked",
            "done",
            "cancelled"
        ])
    );
    assert_eq!(data["priorities"], json!(["P0", "P1", "P2", "P3"]));
    assert_eq!(
        data["editable_fields"],
        json!(["title", "body", "status", "priority", "labels", "deps"])
    );
    let limits = &data["editable_field_limits"];
    assert_eq!(limits["title"]["max_chars"], 500);
    assert_eq!(limits["body"]["max_utf8_bytes"], 1_048_576);
    assert_eq!(limits["status"]["values"], data["statuses"]);
    assert_eq!(limits["priority"]["values"], data["priorities"]);
    assert_eq!(limits["labels"]["max_count"], 32);
    assert_eq!(limits["labels"]["item_max_chars"], 64);
    assert_eq!(
        limits["labels"]["item_allowed"],
        "ASCII letters, digits and -_.:"
    );
    assert_eq!(limits["deps"]["max_count"], 1000);
    assert_eq!(data["backend"], "remote");
    assert_eq!(data["receipt_recovery"], true);
    assert_eq!(
        data["attachment_limits"],
        json!({
            "payload_bytes": 20_971_520, "original_bytes": 268_435_456,
            "task_count": 32, "task_stored_bytes": 52_428_800,
            "project_stored_bytes": 1_073_741_824, "batch_count": 32,
            "batch_original_bytes": 536_870_912,
            "preview_media_types": ["image/png", "image/jpeg", "image/gif", "image/webp", "image/bmp"]
        })
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn every_advertised_attachment_operation_is_accepted_by_the_cli() {
    let project = Project::new();
    let info = project.run(&["viewer", "info"]).data();
    let mut probed = Vec::new();
    for operation in info["operations"].as_array().unwrap() {
        let operation = operation.as_str().unwrap();
        if !operation.starts_with("attachment-") {
            continue;
        }
        let id = project
            .add_plain("capability probe", TaskStatus::Ready)
            .to_string();
        let source = project.data_root.path().join("probe.txt");
        fs::write(&source, b"synthetic attachment").unwrap();
        let attached_id = if matches!(operation, "attachment-get" | "attachment-detach") {
            let added = project
                .run(&[
                    "attachment",
                    "add",
                    &id,
                    "--expect-version",
                    "1",
                    "--file",
                    source.to_str().unwrap(),
                ])
                .data();
            added["attachments"][0]["display_id"]
                .as_str()
                .unwrap()
                .to_owned()
        } else {
            String::new()
        };
        let tail = match operation {
            "attachment-add" => vec![
                "attachment",
                "add",
                &id,
                "--expect-version",
                "1",
                "--file",
                source.to_str().unwrap(),
            ],
            "attachment-get" => vec!["attachment", "get", &id, &attached_id],
            "attachment-detach" => vec![
                "attachment",
                "detach",
                &id,
                &attached_id,
                "--expect-version",
                "2",
            ],
            "attachment-clipboard" => vec!["attachment", "clipboard"],
            _ => panic!("advertised attachment operation has no CLI probe: {operation}"),
        };
        // A default Windows build has no injectable source. Check CLI parsing
        // only: hiding PowerShell from PATH cannot disable native Win32 capture.
        #[cfg(all(windows, not(feature = "test-hooks")))]
        if operation == "attachment-clipboard" {
            let output = support::process::command(env!("CARGO_BIN_EXE_tasks"))
                .args(["attachment", "clipboard", "--help"])
                .output()
                .unwrap();
            assert!(output.status.success());
            probed.push(operation);
            continue;
        }
        let args = viewer_args(project.data_root.path(), Some(&project.id_text()), &tail);
        // Native Linux defaults fail headless; test-hooks uses an invalid source
        // to check the interop mapping without ever opening the desktop clipboard.
        let helper_root = project.data_root.path().join("no-clipboard-helpers");
        fs::create_dir_all(&helper_root).unwrap();
        fs::write(helper_root.join("formats.json"), b"invalid fixture JSON").unwrap();
        let output = support::process::command(env!("CARGO_BIN_EXE_tasks"))
            .args(args)
            .current_dir(&helper_root)
            .env("PATH", &helper_root)
            .env("TASKS_TEST_WIN32_CLIPBOARD_SOURCE", &helper_root)
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("WSL_DISTRO_NAME")
            .env_remove("WSL_INTEROP")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("not implemented in this build"),
            "{operation}: {stderr}"
        );
        if operation == "attachment-clipboard" {
            assert_eq!(output.status.code(), Some(6));
            let error: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(error["error"]["code"], "interop", "{operation}: {stderr}");
        } else {
            assert!(output.status.success(), "{operation}: {stderr}");
            let result: Value = serde_json::from_slice(&output.stdout).unwrap();
            match operation {
                "attachment-add" => {
                    assert_eq!(result["data"]["attachments"].as_array().unwrap().len(), 1)
                }
                "attachment-get" => assert_eq!(
                    fs::read(result["data"]["items"][0]["path"].as_str().unwrap()).unwrap(),
                    b"synthetic attachment"
                ),
                "attachment-detach" => {
                    assert_eq!(result["data"]["detached"].as_array().unwrap().len(), 1)
                }
                _ => unreachable!(),
            }
        }
        probed.push(operation);
    }
    assert_eq!(
        probed,
        [
            "attachment-add",
            "attachment-get",
            "attachment-detach",
            "attachment-clipboard"
        ]
    );
}

#[test]
fn viewer_commands_require_json_format() {
    let empty = tempfile::tempdir().unwrap();
    let missing = empty.path().join("never-created");
    for tail in [
        vec!["viewer", "info"],
        vec!["viewer", "projects", "--request-file", "-"],
        vec!["viewer", "tasks", "--request-file", "-"],
    ] {
        let mut args = vec![
            "--data-root".to_string(),
            missing.display().to_string(),
            "--format".to_string(),
            "text".to_string(),
        ];
        args.extend(tail.iter().map(|arg| arg.to_string()));
        let run = spawn(&args, None);
        assert_eq!(run.code, EXIT_USAGE, "stderr: {}", run.stderr);
        assert!(
            run.stdout.is_empty(),
            "a text-mode usage error must not print a document"
        );
        assert!(
            run.stderr.contains("viewer commands are JSON-only"),
            "stderr: {}",
            run.stderr
        );
    }
    assert!(
        !missing.exists(),
        "the JSON-format check runs before any store access"
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn malformed_oversized_and_unreadable_requests_are_rejected() {
    let project = Project::new();

    let malformed = write_request(project.data_root.path(), "malformed.json", "{\"scope\":");
    project
        .run(&[
            "viewer",
            "tasks",
            "--request-file",
            malformed.to_str().unwrap(),
        ])
        .fails_with_message(EXIT_USAGE, "usage", "not valid JSON");

    let trailing = write_request(project.data_root.path(), "trailing.json", "{} {}");
    project
        .run(&[
            "viewer",
            "tasks",
            "--request-file",
            trailing.to_str().unwrap(),
        ])
        .fails_with_message(EXIT_USAGE, "usage", "after the JSON document");

    let blank = write_request(project.data_root.path(), "blank.json", "   \n");
    project
        .run(&["viewer", "tasks", "--request-file", blank.to_str().unwrap()])
        .fails_with_message(EXIT_USAGE, "usage", "is empty");

    let array = write_request(project.data_root.path(), "array.json", "[]");
    project
        .run(&["viewer", "tasks", "--request-file", array.to_str().unwrap()])
        .fails_with_message(EXIT_USAGE, "usage", "must be a JSON object");

    // The size check runs before parsing, so the payload never has to be JSON.
    let oversized = vec![b'x'; MAX_REQUEST_BYTES + 1];
    let path = write_request_bytes(project.data_root.path(), "oversized.json", &oversized);
    let error = project
        .run(&["viewer", "tasks", "--request-file", path.to_str().unwrap()])
        .fails_with_message(EXIT_USAGE, "usage", "8388608");
    assert!(
        !error["message"]
            .as_str()
            .unwrap()
            .contains("not valid JSON"),
        "the size limit must win before parsing: {error}"
    );

    // Whitespace does not count towards the signed wire payload.
    let mut at_limit = b"{}".to_vec();
    at_limit.resize(MAX_REQUEST_BYTES, b' ');
    let path = write_request_bytes(project.data_root.path(), "at-limit.json", &at_limit);
    project
        .run(&["viewer", "tasks", "--request-file", path.to_str().unwrap()])
        .ok();

    // A compact 8 MiB query exceeds the transport ceiling once wrapped.
    let sent = project.host.gateway.requests();
    let prefix = "{\"scope\":\"all\",\"query\":\"";
    let suffix = "\"}";
    let filler = "a".repeat(MAX_REQUEST_BYTES - prefix.len() - suffix.len());
    let mut boundary = Vec::with_capacity(MAX_REQUEST_BYTES);
    boundary.extend_from_slice(prefix.as_bytes());
    boundary.extend_from_slice(filler.as_bytes());
    boundary.extend_from_slice(suffix.as_bytes());
    assert_eq!(boundary.len(), MAX_REQUEST_BYTES);
    let path = write_request_bytes(project.data_root.path(), "at-limit.json", &boundary);
    let run = project.run(&["viewer", "tasks", "--request-file", path.to_str().unwrap()]);
    run.fails_with_message(EXIT_USAGE, "validation", "8388608");
    assert_eq!(project.host.gateway.requests(), sent);

    // A missing request file is an IO error, not a usage error.
    let absent = request_path(project.data_root.path(), "absent.json");
    project
        .run(&[
            "viewer",
            "tasks",
            "--request-file",
            absent.to_str().unwrap(),
        ])
        .fails(EXIT_IO_OR_DATABASE, "io");

    project
        .run_stdin(&["viewer", "tasks", "--request-file", "-"], br#"{"scope":"#)
        .fails_with_message(EXIT_USAGE, "usage", "not valid JSON");
    let run = project.run_stdin(
        &["viewer", "tasks", "--request-file", "-"],
        b"{\"scope\":\"all\"}",
    );
    assert_eq!(run.code, 0, "stdin requests are accepted: {}", run.stderr);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn duplicate_json_keys_are_rejected_at_every_object_level() {
    let project = Project::new();
    let id = project.add_plain("task", TaskStatus::Ready);

    project
        .viewer_text("tasks", "{\"scope\":\"all\",\"scope\":\"open\"}")
        .fails_with_message(EXIT_USAGE, "usage", "duplicate JSON key 'scope'");

    let name = format!("dup-projects-{}.json", Uuid::new_v4());
    let path = write_request(project.data_root.path(), &name, "{\"limit\":1,\"limit\":2}");
    let args = viewer_args(
        project.data_root.path(),
        None,
        &[
            "viewer",
            "projects",
            "--request-file",
            path.to_str().unwrap(),
        ],
    );
    spawn(&args, None).fails_with_message(EXIT_USAGE, "usage", "duplicate JSON key 'limit'");

    let document = format!(
        "{{\"id\":{id},\"expect_version\":1,\"changes\":{{\"title\":\"a\",\"title\":\"b\"}}}}"
    );
    project.viewer_text("update", &document).fails_with_message(
        EXIT_USAGE,
        "usage",
        "duplicate JSON key 'title'",
    );

    let document =
        format!("{{\"id\":{id},\"expect_version\":1,\"changes\":{{}},\"changes\":{{}}}}");
    project.viewer_text("update", &document).fails_with_message(
        EXIT_USAGE,
        "usage",
        "duplicate JSON key 'changes'",
    );

    assert_eq!(
        task_version(&project, id),
        1,
        "rejected requests must not write"
    );
    assert_eq!(task_events(&project, id), 1);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn unknown_fields_and_wrong_types_are_rejected() {
    let project = Project::new();
    let id = project.add_plain("task", TaskStatus::Ready);

    for (document, needle) in [
        (json!({"bogus": 1}), "unknown viewer request field 'bogus'"),
        (
            json!({"offset": "0"}),
            "'offset' must be a whole number, found a string",
        ),
        (
            json!({"labels": "needs-human"}),
            "'labels' must be an array of strings, found a string",
        ),
        (
            json!({"statuses": ["todo", 3]}),
            "'statuses' must be an array of strings, found a number",
        ),
        (
            json!({"sort": []}),
            "'sort' must be a string, found an array",
        ),
    ] {
        project
            .viewer("tasks", document)
            .fails_with_message(EXIT_USAGE, "usage", needle);
    }

    for (document, needle) in [
        (
            json!({"id": id, "expect_version": 1, "changes": {"mystery": 1}}),
            "unknown viewer request field 'mystery'",
        ),
        (
            json!({"id": id, "expect_version": 1}),
            "missing the required field 'changes'",
        ),
        (
            json!({"id": id, "expect_version": 1, "changes": []}),
            "must be a JSON object, found an array",
        ),
        (
            json!({"id": id, "expect_version": 1, "changes": {"deps": ["T-1"]}}),
            "'deps' must be an array of whole numbers, found a string",
        ),
        (
            json!({"id": id, "expect_version": 1, "changes": {"deps": [-1]}}),
            "'deps' items must be whole numbers that are zero or greater",
        ),
    ] {
        project
            .viewer("update", document)
            .fails_with_message(EXIT_USAGE, "usage", needle);
    }

    let empty = &project.data_root;
    for (document, needle) in [
        (
            json!({"extra": true}),
            "unknown viewer request field 'extra'",
        ),
        (
            json!({"query": 5}),
            "'query' must be a string, found a number",
        ),
    ] {
        let name = format!("bad-{}.json", Uuid::new_v4());
        let path = write_request(empty.path(), &name, &document.to_string());
        let args = viewer_args(
            empty.path(),
            None,
            &[
                "viewer",
                "projects",
                "--request-file",
                path.to_str().unwrap(),
            ],
        );
        spawn(&args, None).fails_with_message(EXIT_USAGE, "usage", needle);
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn presence_aware_fields_distinguish_absent_null_and_duplicate() {
    let project = Project::new();
    let id = project.add_plain("task", TaskStatus::Ready);

    // `snapshot` is the one field that documents an explicit null.
    let data = project.tasks(json!({"snapshot": null}));
    assert_eq!(ids(&data), [id]);

    for (document, field) in [
        (json!({"scope": null}), "scope"),
        (json!({"query": null}), "query"),
        (json!({"labels": null}), "labels"),
        (json!({"offset": null}), "offset"),
        (json!({"limit": null}), "limit"),
        (json!({"statuses": null}), "statuses"),
        (json!({"direction": null}), "direction"),
    ] {
        project.viewer("tasks", document).fails_with_message(
            EXIT_USAGE,
            "usage",
            &format!("'{field}' must not be null"),
        );
    }
    project
        .viewer("tasks", json!({"snapshot": 3}))
        .fails_with_message(
            EXIT_USAGE,
            "usage",
            "'snapshot' must be a string or null, found a number",
        );

    // An absent change keeps the field, an explicit null is invalid, and a
    // duplicated key is invalid even when both values are strings.
    update(
        project.data_root.path(),
        &project.id,
        json!({"id": id, "expect_version": 1, "changes": {"priority": "P1"}}),
    )
    .data();
    let shown = project.run(&["viewer", "show", "T-1"]).data();
    assert_eq!(shown["body"], "body");
    assert_eq!(shown["priority"], "P1");

    update(
        project.data_root.path(),
        &project.id,
        json!({"id": id, "expect_version": 2, "changes": {"body": null}}),
    )
    .fails_with_message(EXIT_USAGE, "usage", "'body' must not be null");

    let document = format!(
        "{{\"id\":{id},\"expect_version\":2,\"changes\":{{\"body\":\"a\",\"body\":\"b\"}}}}"
    );
    project.viewer_text("update", &document).fails_with_message(
        EXIT_USAGE,
        "usage",
        "duplicate JSON key 'body'",
    );

    assert_eq!(task_version(&project, id), 2);
    assert_eq!(task_events(&project, id), 2);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn enum_offset_and_limit_bounds_are_rejected() {
    let project = Project::new();

    for (document, needle) in [
        (
            json!({"scope": "closed"}),
            "'scope' has the unsupported value 'closed'; supported values are open, all",
        ),
        (
            json!({"sort": "random"}),
            "'sort' has the unsupported value 'random'; supported values are id, priority, status, title, created, updated",
        ),
        (
            json!({"direction": "sideways"}),
            "'direction' has the unsupported value 'sideways'; supported values are asc, desc",
        ),
        (
            json!({"readiness": "later"}),
            "'readiness' has the unsupported value 'later'; supported values are any, runnable, waiting",
        ),
        (
            json!({"statuses": ["finished"]}),
            "supported values are draft, todo, in-progress, to-verify, blocked, done, cancelled",
        ),
        (
            json!({"priorities": ["P4"]}),
            "'priorities' has the unsupported value 'P4'; supported values are P0, P1, P2, P3",
        ),
        (
            json!({"offset": -1}),
            "'offset' must be a whole number that is zero or greater",
        ),
        (
            json!({"offset": 9223372036854775808u64}),
            "'offset' must fit the signed 64-bit integer range",
        ),
        (json!({"limit": 0}), "'limit' must be between 1 and 200; got 0"),
        (
            json!({"limit": 201}),
            "'limit' must be between 1 and 200; got 201",
        ),
        (
            json!({"limit": -3}),
            "'limit' must be a whole number that is zero or greater",
        ),
    ] {
        project
            .viewer("tasks", document)
            .fails_with_message(EXIT_USAGE, "usage", needle);
    }

    for (document, needle) in [
        (
            json!({"state": "open"}),
            "'state' has the unsupported value 'open'; supported values are all, has-open, has-blocked, complete, empty, unavailable",
        ),
        (
            json!({"sort": "uuid"}),
            "'sort' has the unsupported value 'uuid'; supported values are name, open, total, blocked, started, last-write, progress",
        ),
        (
            json!({"offset": -1}),
            "'offset' must be a whole number that is zero or greater",
        ),
        (
            json!({"limit": 201}),
            "'limit' must be between 1 and 200; got 201",
        ),
    ] {
        let name = format!("bad-{}.json", Uuid::new_v4());
        let path = write_request(project.data_root.path(), &name, &document.to_string());
        let args = viewer_args(
            project.data_root.path(),
            None,
            &["viewer", "projects", "--request-file", path.to_str().unwrap()],
        );
        spawn(&args, None).fails_with_message(EXIT_USAGE, "usage", needle);
    }

    // Both boundaries that are allowed.
    assert_eq!(
        project.tasks(json!({"scope": "all", "limit": 1}))["limit"],
        1
    );
    assert_eq!(
        project.tasks(json!({"scope": "all", "limit": 200}))["limit"],
        200
    );
    assert_eq!(
        project.tasks(json!({"scope": "all", "offset": 0}))["offset"],
        0
    );
}

fn canonical_text(path: &Path) -> String {
    fs::canonicalize(path)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

fn sorted_project_ids(data: &Value) -> Vec<String> {
    let mut ids = project_ids(data);
    ids.sort();
    ids
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn projects_list_two_bindings_of_one_uuid_once_with_stats() {
    let project = Project::new();
    let data_root = &project.data_root;
    let id = project.id;
    let first = bind_root(data_root.path(), "Alpha", &id);
    let second = bind_root(data_root.path(), "alpha-2", &id);
    let first_text = canonical_text(&first);
    let second_text = canonical_text(&second);
    for status in [
        TaskStatus::Done,
        TaskStatus::Cancelled,
        TaskStatus::Blocked,
        TaskStatus::Ready,
    ] {
        project.add_plain("task", status);
    }
    let run = projects(data_root.path(), json!({"state": "all"}));
    let envelope = run.ok();
    assert!(
        envelope["project_id"].is_null(),
        "the project catalog has no project context"
    );
    let data = &envelope["data"];
    assert_eq!(data["protocol_version"], 1);
    assert_eq!(data["total_count"], 1);
    assert_eq!(data["offset"], 0);
    assert_eq!(data["limit"], 100);
    assert_eq!(data["has_more"], false);
    assert!(data["next_offset"].is_null());
    let items = data["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "one UUID is one row");
    let item = &items[0];
    assert_eq!(item["project_id"], id.to_string());
    assert_eq!(item["name"], "Fixture", "the server owns the display name");
    assert_eq!(item["roots"], json!([first_text, second_text]));
    assert_eq!(item["availability"], "available");
    assert!(item["error"].is_null());
    assert!(item["sampled_at_ms"].as_i64().unwrap() > 0);
    let stats = &item["stats"];
    assert_eq!(stats["total"], 4);
    assert_eq!(stats["open"], 2, "blocked and todo count as open");
    assert_eq!(stats["blocked"], 1);
    assert_eq!(stats["done"], 1);
    assert_eq!(stats["cancelled"], 1);
    let started = stats["started_ms"].as_i64().unwrap();
    let last_write = stats["last_write_ms"].as_i64().unwrap();
    assert!(started > 0 && last_write >= started);
    assert!((stats["progress_percent"].as_f64().unwrap() - 100.0 / 3.0).abs() < 1e-9);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn task_pages_return_the_documented_fields_without_bodies() {
    let project = Project::new();
    let prerequisite = project.add_plain("prerequisite", TaskStatus::Done);
    let id = project.add(
        "member",
        TaskStatus::InProgress,
        Priority::P0,
        &["Needs-Human", "Beta"],
        vec![prerequisite],
    );

    let data = project.tasks(json!({"scope": "all", "query": "member", "limit": 1}));
    assert_eq!(data["protocol_version"], 1);
    assert_eq!(data["total_count"], 1);
    assert_eq!(data["offset"], 0);
    assert_eq!(data["limit"], 1);
    assert_eq!(data["has_more"], false);
    assert!(data["next_offset"].is_null());
    let items = data["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item["id"], id);
    assert_eq!(item["title"], "member");
    assert_eq!(item["status"], "in-progress");
    assert_eq!(item["priority"], "P0");
    assert_eq!(item["version"], 1);
    assert_eq!(
        item["labels"],
        json!(["beta", "needs-human"]),
        "labels are normalized and sorted"
    );
    assert_eq!(item["dependency_count"], 1);
    assert_eq!(item["waiting_dependency_count"], 0);
    let created = item["created_ms"].as_i64().unwrap();
    let updated = item["updated_ms"].as_i64().unwrap();
    assert!(created > 0 && updated > 0);
    let mut keys = item
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    keys.sort();
    assert_eq!(
        keys,
        [
            "attachment_count",
            "created_ms",
            "dependency_count",
            "display_id",
            "id",
            "labels",
            "priority",
            "status",
            "title",
            "updated_ms",
            "verifying_dependency_count",
            "version",
            "waiting_dependency_count",
        ],
        "a task page item exposes exactly the documented fields"
    );

    // A waiting dependency is counted, and a terminal dependency is not.
    let waiting = project.add(
        "waits",
        TaskStatus::Ready,
        Priority::P2,
        &[],
        vec![id, prerequisite],
    );
    let data = project.tasks(json!({"scope": "all", "query": "waits"}));
    assert_eq!(ids(&data), [waiting]);
    let item = &data["items"][0];
    assert_eq!(item["dependency_count"], 2);
    assert_eq!(
        item["waiting_dependency_count"], 1,
        "only the non-terminal prerequisite waits"
    );

    // Pages never embed the body, dependency IDs or rules.
    let body = "body text that must not appear in a page";
    let described = project.add_body("described", body, TaskStatus::Ready);
    let data = project.tasks(json!({"scope": "all", "query": "described"}));
    assert_eq!(ids(&data), [described]);
    let serialized = data.to_string();
    assert!(
        !serialized.contains(body),
        "task pages must not embed bodies: {serialized}"
    );
    assert!(data["items"][0].get("deps").is_none());
    assert!(data["items"][0].get("rules").is_none());

    // The end of a page set is an empty success page, not an error.
    let end = project.tasks(json!({"scope": "all", "offset": 4, "limit": 5}));
    assert_eq!(end["total_count"], 4);
    assert!(end["items"].as_array().unwrap().is_empty());
    assert_eq!(end["has_more"], false);
    assert!(end["next_offset"].is_null());
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn task_filters_combine_scope_status_priority_labels_and_readiness() {
    let project = Project::new();
    let todo = project.add_plain("todo", TaskStatus::Ready);
    let progress = project.add(
        "in progress",
        TaskStatus::InProgress,
        Priority::P1,
        &[],
        vec![],
    );
    let blocked = project.add("blocked", TaskStatus::Blocked, Priority::P0, &[], vec![]);
    let done = project.add_plain("done", TaskStatus::Done);
    let cancelled = project.add_plain("cancelled", TaskStatus::Cancelled);
    let human = project.add(
        "needs human",
        TaskStatus::Ready,
        Priority::P2,
        &["needs-human"],
        vec![],
    );
    let waiting = project.add(
        "waiting",
        TaskStatus::Ready,
        Priority::P2,
        &[],
        vec![blocked],
    );
    let satisfied = project.add(
        "satisfied",
        TaskStatus::Ready,
        Priority::P2,
        &[],
        vec![done],
    );
    let cancelled_dep = project.add(
        "cancelled dependency",
        TaskStatus::Ready,
        Priority::P2,
        &[],
        vec![cancelled],
    );
    let both = project.add(
        "both labels",
        TaskStatus::Ready,
        Priority::P3,
        &["needs-human", "beta"],
        vec![],
    );

    let query = |document: Value| ids(&project.tasks(document));

    assert_eq!(
        query(json!({"sort": "id", "limit": 200})),
        [
            todo,
            progress,
            blocked,
            human,
            waiting,
            satisfied,
            cancelled_dep,
            both
        ],
        "the default scope hides only done and cancelled"
    );
    assert_eq!(
        query(json!({"scope": "all", "sort": "id", "limit": 200})),
        [
            todo,
            progress,
            blocked,
            done,
            cancelled,
            human,
            waiting,
            satisfied,
            cancelled_dep,
            both
        ]
    );
    assert_eq!(
        query(json!({"statuses": ["todo"], "sort": "id", "limit": 200})),
        [todo, human, waiting, satisfied, cancelled_dep, both]
    );
    assert_eq!(
        query(json!({"statuses": ["done"], "sort": "id"})),
        Vec::<u64>::new(),
        "an explicit status still intersects the open scope"
    );
    let mut expected = vec![todo, human, waiting, satisfied, cancelled_dep, both];
    expected.push(cancelled);
    expected.sort();
    assert_eq!(
        query(
            json!({"scope": "all", "statuses": ["todo", "cancelled"], "sort": "id", "limit": 200})
        ),
        expected
    );
    assert_eq!(
        query(json!({"scope": "all", "statuses": ["done"], "sort": "id"})),
        [done]
    );
    assert_eq!(
        query(json!({"scope": "all", "priorities": ["P0", "P1"], "sort": "id"})),
        [progress, blocked]
    );
    assert_eq!(
        query(json!({"scope": "all", "labels": ["needs-human"], "sort": "id"})),
        [human, both]
    );
    assert_eq!(
        query(json!({"scope": "all", "labels": ["needs-human", "beta"], "sort": "id"})),
        [both],
        "labels require every selected label"
    );
    assert_eq!(
        query(json!({"scope": "all", "labels": ["BETA"], "sort": "id"})),
        [both],
        "label filters normalize"
    );

    // Readiness is separate from explicit blocked status: a blocked task is
    // never runnable, and a cancelled dependency does not satisfy readiness,
    // so its dependent waits (spec.md: cancelled prerequisites remain
    // unsatisfied).
    assert_eq!(
        query(json!({"scope": "all", "readiness": "runnable", "sort": "id"})),
        [todo, progress, satisfied]
    );
    assert_eq!(
        query(json!({"scope": "all", "readiness": "waiting", "sort": "id"})),
        [waiting, cancelled_dep]
    );

    let store_ids = ids(&project.run(&["list"]).data());
    assert_eq!(
        store_ids,
        [progress, todo, satisfied],
        "the store default selection orders by priority then id"
    );
    assert_eq!(
        project.tasks(json!({"scope": "all", "readiness": "runnable", "limit": 200}))["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        store_ids,
        "viewer readiness reuses the store predicate and priority order"
    );

    // Filter groups combine with AND.
    assert_eq!(
        query(json!({
            "scope": "all",
            "statuses": ["todo"],
            "priorities": ["P2"],
            "labels": ["needs-human"],
            "readiness": "any",
            "sort": "id"
        })),
        [human]
    );
    assert_eq!(
        query(json!({"scope": "all", "readiness": "runnable", "query": "sat", "sort": "id"})),
        [satisfied]
    );
    assert_eq!(
        query(json!({"scope": "all", "readiness": "waiting", "query": "todo"})),
        Vec::<u64>::new(),
        "a query that matches no waiting task stays empty"
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn task_query_matches_literal_characters_ids_and_bodies() {
    let project = Project::new();
    let percent = project.add_plain("50% off", TaskStatus::Ready);
    let percent_plain = project.add_plain("50 off", TaskStatus::Ready);
    let underscore = project.add_plain("a_b", TaskStatus::Ready);
    let quote = project.add_plain("O'Brien notes", TaskStatus::Ready);
    let backslash = project.add_plain("C:\\temp", TaskStatus::Ready);
    let unicode = project.add_plain(
        "Za\u{17c}\u{f3}\u{142}\u{107} g\u{119}\u{15b}l\u{105}",
        TaskStatus::Ready,
    );
    let ascii_upper = project.add_plain("ALPHA release", TaskStatus::Ready);
    let body_only = project.add_body(
        "plain title",
        "buried \u{17c}ubr needle and 42",
        TaskStatus::Ready,
    );
    let numeric = project.add_plain("numeric target", TaskStatus::Ready);

    let query = |text: &str| {
        ids(&project.tasks(json!({"scope": "all", "query": text, "sort": "id", "limit": 200})))
    };

    assert_eq!(query("50%"), [percent], "the wildcard stays literal");
    assert_eq!(query("50"), [percent, percent_plain]);
    assert_eq!(query("%"), [percent]);
    assert_eq!(query("_"), [underscore]);
    assert_eq!(query("a_b"), [underscore]);
    assert_eq!(query("o'brien"), [quote], "ASCII case folds");
    assert_eq!(query("O'Brien"), [quote]);
    assert_eq!(query("\\"), [backslash], "a backslash stays literal");
    assert_eq!(query("za\u{17c}\u{f3}\u{142}\u{107}"), [unicode]);
    assert_eq!(
        query("ZA\u{17b}\u{d3}\u{141}\u{106}"),
        Vec::<u64>::new(),
        "non-ASCII case is matched exactly"
    );
    assert_eq!(query("alpha"), [ascii_upper]);
    assert_eq!(query("  alpha  "), [ascii_upper], "queries are trimmed");
    assert_eq!(
        query("\u{17c}ubr"),
        [body_only],
        "task search reads the body without returning it"
    );
    assert_eq!(query("plain title"), [body_only]);

    // A complete T-<digits> query matches the numeric ID and nothing else.
    let padded = format!("T-{numeric:03}");
    let unpadded = format!("t-{numeric}");
    let over_padded = format!("T-{numeric:04}");
    assert_eq!(query(&padded), [numeric]);
    assert_eq!(query(&unpadded), [numeric]);
    assert_eq!(query(&over_padded), [numeric]);
    assert_eq!(
        query("T-999"),
        Vec::<u64>::new(),
        "an unknown T-ID is an empty page, not an error"
    );
    assert_eq!(query("").len(), 9, "an empty query matches every task");
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn task_sort_keys_both_directions_with_id_tie_break() {
    let project = Project::new();
    let alpha_lower = project.add("alpha", TaskStatus::Ready, Priority::P2, &[], vec![]);
    let alpha_upper = project.add("ALPHA", TaskStatus::Ready, Priority::P2, &[], vec![]);
    let alpha_mixed = project.add("Alpha", TaskStatus::Ready, Priority::P2, &[], vec![]);
    let zebra = project.add("Zebra", TaskStatus::Ready, Priority::P1, &[], vec![]);
    let zubr = project.add("\u{17c}ubr", TaskStatus::Done, Priority::P1, &[], vec![]);
    let beta = project.add("beta", TaskStatus::Blocked, Priority::P0, &[], vec![]);
    let gamma = project.add("gamma", TaskStatus::Blocked, Priority::P0, &[], vec![]);
    let delta = project.add("delta", TaskStatus::Cancelled, Priority::P3, &[], vec![]);

    let mut conn = project.conn();
    let mut set_times = |id: u64, created: i64, updated: i64| {
        conn.execute(
            "UPDATE tasks SET created_ms=$1, updated_ms=$2 WHERE id=$3",
            &[&created, &updated, &(id as i64)],
        )
        .unwrap();
    };
    for id in [alpha_lower, alpha_upper, alpha_mixed] {
        set_times(id, 1000, 1500);
    }
    for id in [zebra, zubr] {
        set_times(id, 2000, 2500);
    }
    for id in [beta, gamma] {
        set_times(id, 500, 3000);
    }
    set_times(delta, 3000, 500);

    let order = |sort: &str, direction: &str| {
        ids(&project.tasks(json!({
            "scope": "all",
            "sort": sort,
            "direction": direction,
            "limit": 200
        })))
    };
    let cases: Vec<(&str, &str, Vec<u64>)> = vec![
        ("id", "asc", vec![1, 2, 3, 4, 5, 6, 7, 8]),
        ("id", "desc", vec![8, 7, 6, 5, 4, 3, 2, 1]),
        ("priority", "asc", vec![6, 7, 4, 5, 1, 2, 3, 8]),
        ("priority", "desc", vec![8, 1, 2, 3, 4, 5, 6, 7]),
        ("status", "asc", vec![1, 2, 3, 4, 6, 7, 5, 8]),
        ("status", "desc", vec![8, 5, 6, 7, 1, 2, 3, 4]),
        ("title", "asc", vec![2, 3, 1, 6, 8, 7, 4, 5]),
        ("title", "desc", vec![5, 4, 7, 8, 6, 1, 3, 2]),
        ("created", "asc", vec![6, 7, 1, 2, 3, 4, 5, 8]),
        ("created", "desc", vec![8, 4, 5, 1, 2, 3, 6, 7]),
        ("updated", "asc", vec![8, 1, 2, 3, 4, 5, 6, 7]),
        ("updated", "desc", vec![6, 7, 4, 5, 1, 2, 3, 8]),
    ];
    for (sort, direction, expected) in cases {
        assert_eq!(
            order(sort, direction),
            expected,
            "sort {sort} direction {direction}"
        );
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn task_pages_respect_limit_offset_and_end_boundaries() {
    let project = Project::new();
    for index in 1..=5 {
        project.add_plain(&format!("task {index}"), TaskStatus::Ready);
    }

    let defaults = project.tasks(json!({"scope": "all"}));
    assert_eq!(defaults["total_count"], 5);
    assert_eq!(defaults["offset"], 0);
    assert_eq!(defaults["limit"], 100, "the documented default limit");
    assert_eq!(defaults["has_more"], false);
    assert!(defaults["next_offset"].is_null());
    assert_eq!(ids(&defaults), [1, 2, 3, 4, 5]);

    let first = project.tasks(json!({"scope": "all", "limit": 2}));
    assert_eq!(ids(&first), [1, 2]);
    assert_eq!(first["total_count"], 5);
    assert_eq!(first["has_more"], true);
    assert_eq!(first["next_offset"], 2);
    let token = first["snapshot"].as_str().unwrap().to_string();

    let second = project.tasks(json!({
        "scope": "all",
        "limit": 2,
        "offset": 2,
        "snapshot": token
    }));
    assert_eq!(ids(&second), [3, 4]);
    assert_eq!(second["offset"], 2);
    assert_eq!(second["total_count"], 5);
    assert_eq!(second["has_more"], true);
    assert_eq!(second["next_offset"], 4);

    let last = project.tasks(json!({"scope": "all", "limit": 2, "offset": 4}));
    assert_eq!(ids(&last), [5]);
    assert_eq!(last["has_more"], false);
    assert!(last["next_offset"].is_null());

    let ends_exactly = project.tasks(json!({"scope": "all", "limit": 2, "offset": 3}));
    assert_eq!(ids(&ends_exactly), [4, 5]);
    assert_eq!(ends_exactly["has_more"], false);
    assert!(ends_exactly["next_offset"].is_null());

    for offset in [5, 6, 1_000_000] {
        let beyond = project.tasks(json!({"scope": "all", "limit": 200, "offset": offset}));
        assert!(
            beyond["items"].as_array().unwrap().is_empty(),
            "offset {offset}"
        );
        assert_eq!(beyond["total_count"], 5, "offset {offset} still counts");
        assert_eq!(beyond["has_more"], false);
        assert!(beyond["next_offset"].is_null());
        assert_eq!(beyond["offset"], offset);
    }

    // A page far into a larger list is served by SQL with the same contract.
    let deep = project;
    deep.conn().batch_execute("INSERT INTO tasks SELECT project_id,n,'deep','body','todo',1,1,1,'P2' FROM project CROSS JOIN generate_series(6,250) AS n; UPDATE project SET next_task_number=251").unwrap();
    let page = deep.tasks(json!({"scope": "all", "offset": 200, "limit": 50}));
    assert_eq!(page["total_count"], 250);
    assert_eq!(ids(&page), (201..=250).collect::<Vec<u64>>());
    assert_eq!(page["has_more"], false);
    assert!(page["next_offset"].is_null());
    let single = deep.tasks(json!({"scope": "all", "offset": 249, "limit": 1}));
    assert_eq!(ids(&single), [250]);
    assert!(single["next_offset"].is_null());
    let past_end = deep.tasks(json!({"scope": "all", "offset": 250, "limit": 1}));
    assert_eq!(past_end["total_count"], 250);
    assert!(past_end["items"].as_array().unwrap().is_empty());
    assert!(past_end["next_offset"].is_null());
    assert_eq!(page["limit"], 50);
    assert_eq!(page["offset"], 200);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn task_snapshot_binds_events_counts_and_parameters() {
    let project = Project::new();
    for index in 1..=5 {
        project.add_plain(&format!("task {index}"), TaskStatus::Ready);
    }

    let page = project.tasks(json!({"scope": "all", "limit": 2}));
    let token = page["snapshot"].as_str().unwrap().to_string();
    let decoded = decode_token(&token);
    assert_eq!(decoded["v"], 1);
    assert_eq!(decoded["kind"], "tasks");
    assert_eq!(decoded["project"], project.id_text());
    assert_eq!(decoded["count"], 5);
    assert_eq!(
        decoded["params"],
        json!({
            "query": "",
            "scope": "all",
            "statuses": [],
            "priorities": [],
            "labels": [],
            "readiness": "any",
            "sort": "priority",
            "direction": "asc"
        })
    );
    assert!(!decoded["file"].as_str().unwrap().is_empty());
    let max_event: i64 = project
        .conn()
        .query_one("SELECT MAX(event_id) FROM events", &[])
        .unwrap()
        .get(0);
    assert_eq!(
        decoded["event"], max_event as u64,
        "the token binds the current maximum event ID"
    );

    // A valid token continues the list and keeps the bound count.
    let continued = project.tasks(json!({
        "scope": "all",
        "limit": 2,
        "offset": 2,
        "snapshot": token
    }));
    assert_eq!(continued["snapshot"], token);
    assert_eq!(continued["total_count"], 5);
    assert_eq!(ids(&continued), [3, 4]);

    // The bound count is reused instead of recounted. A row that never entered
    // the event stream changes the table without invalidating the page.
    project
        .conn()
        .execute(
            "INSERT INTO tasks(project_id,id,title,body,status,version,created_ms,updated_ms,priority)
             VALUES ($1,99, 'out of band', 'body', 'todo', 1, 1, 1, 'P2')",
            &[&project.id_text()],
        )
        .unwrap();
    let reused = project.tasks(json!({
        "scope": "all",
        "limit": 2,
        "offset": 2,
        "snapshot": token
    }));
    assert_eq!(
        reused["total_count"], 5,
        "valid-token pages reuse the bound count without recounting"
    );
    assert_eq!(ids(&reused), [3, 4]);
    assert_eq!(reused["has_more"], true);
    assert_eq!(reused["next_offset"], 4);
    let ranked = project.tasks(json!({
        "scope": "all", "limit": 2, "locate_id": 4, "snapshot": token
    }));
    assert_eq!(ranked["total_count"], 5);
    assert_eq!(ranked["location"], json!({"id":4,"index":3}));
    assert_eq!(ids(&ranked), [3, 4]);
    let recounted = project.tasks(json!({"scope": "all", "limit": 2}));
    assert_eq!(recounted["total_count"], 6, "a null snapshot recounts");

    // Query and sort parameters are part of the binding.
    for changed in [
        json!({"scope": "all", "limit": 2, "snapshot": token, "sort": "id"}),
        json!({"scope": "all", "limit": 2, "snapshot": token, "query": "task 3"}),
        json!({"scope": "open", "limit": 2, "snapshot": token}),
        json!({"scope": "all", "limit": 2, "snapshot": token, "direction": "desc"}),
    ] {
        project.viewer("tasks", changed).fails_with_message(
            EXIT_CONFLICT_OR_STALE,
            "stale_snapshot",
            "task list changed since this page was requested",
        );
    }
    project
        .viewer("tasks", json!({"scope": "all", "snapshot": "v1:zz"}))
        .fails_with_message(
            EXIT_CONFLICT_OR_STALE,
            "stale_snapshot",
            "not a valid v1 token",
        );
    project
        .viewer("tasks", json!({"scope": "all", "snapshot": "not-a-token"}))
        .fails_with_message(
            EXIT_CONFLICT_OR_STALE,
            "stale_snapshot",
            "not a valid v1 token",
        );

    // A write in the same millisecond still invalidates the page.
    let mut conn = project.conn();
    conn.execute("INSERT INTO events(project_id,event_id,task_id,entity_type,operation,resulting_version,created_ms,snapshot_json)
       SELECT project_id,event_id+1,NULL,'task','update',1,created_ms,'{}' FROM events ORDER BY event_id DESC LIMIT 1",&[]).unwrap();
    let stamps = conn
        .query(
            "SELECT created_ms FROM events ORDER BY event_id DESC LIMIT 2",
            &[],
        )
        .unwrap()
        .into_iter()
        .map(|r| r.get::<_, i64>(0))
        .collect::<Vec<_>>();
    assert_eq!(stamps.len(), 2);
    assert_eq!(
        stamps[0], stamps[1],
        "the invalidation cannot rely on a changed timestamp"
    );
    project
        .viewer(
            "tasks",
            json!({"scope": "all", "limit": 2, "snapshot": token}),
        )
        .fails_with_message(
            EXIT_CONFLICT_OR_STALE,
            "stale_snapshot",
            "task list changed since this page was requested",
        );
    let fresh = project.tasks(json!({"scope": "all", "limit": 2}));
    assert_eq!(fresh["total_count"], 6);
    assert_ne!(fresh["snapshot"], token);
}
#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn viewer_show_matches_legacy_detail_and_adds_running_timestamps() {
    let project = Project::new();
    let dependency = project.add_plain("dependency", TaskStatus::Ready);
    let title = "Detail task with \u{fc}n\u{ef}code \u{1f600}";
    let body = "line one\nline two\n\u{1f642}\n";

    let before = now_ms();
    let id = project.create(
        title,
        body,
        TaskStatus::Blocked,
        Priority::P1,
        &["Needs-Human", "Viewer"],
        vec![dependency],
    );
    let version = 1u64;
    let after = now_ms();
    let id_text = format!("T-{id:03}");

    let data = project.run(&["viewer", "show", &id_text]).data();
    assert_eq!(data["protocol_version"], 1);

    // Every existing TaskDetail field keeps the legacy `show` value.
    let legacy = spawn(
        &viewer_args(
            project.data_root.path(),
            Some(&project.id_text()),
            &["show", &id_text, "--rules"],
        ),
        None,
    )
    .data();
    assert_eq!(legacy["command"], "show");
    // Plain `show` no longer repeats the dependency IDs; the viewer keeps them.
    assert!(legacy.get("deps").is_none());
    for field in [
        "id",
        "status",
        "priority",
        "version",
        "title",
        "body",
        "labels",
        "dependency_summaries",
        "rule_version",
        "rules",
    ] {
        assert_eq!(
            data[field], legacy[field],
            "viewer show must repeat the legacy detail field '{field}'"
        );
    }
    // The legacy command itself is unchanged: no protocol or timestamp fields.
    assert!(legacy.get("protocol_version").is_none());
    assert!(legacy.get("created_ms").is_none());
    assert!(legacy.get("updated_ms").is_none());

    assert_eq!(data["id"], id);
    assert_eq!(data["title"], title);
    assert_eq!(data["body"], body);
    assert_eq!(data["status"], "blocked");
    assert_eq!(data["priority"], "P1");
    assert_eq!(data["version"], version);
    assert_eq!(data["deps"], json!([dependency]));
    assert_eq!(data["labels"], json!(["needs-human", "viewer"]));
    assert_eq!(
        data["dependency_summaries"],
        json!([{
            "id": dependency,
            "display_id": format!("T-{dependency:03}"),
            "status": "todo",
            "version": 1,
            "title": "dependency"
        }])
    );

    // The timestamps come from the running task store, not from a constant.
    let created = data["created_ms"].as_i64().unwrap();
    let updated = data["updated_ms"].as_i64().unwrap();
    assert_eq!(created, updated, "a fresh task has equal timestamps");
    assert!(
        created >= before && created <= after,
        "created_ms {created} must fall inside the creation window {before}..={after}"
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn viewer_show_reports_missing_tasks_and_invalid_ids() {
    let project = Project::new();
    project.add_plain("task", TaskStatus::Ready);

    project
        .run(&["viewer", "show", "T-999"])
        .fails_with_message(EXIT_NOT_FOUND, "not_found", "T-999");
    // Bare numbers are task IDs now (T-N, KEY-N and N are all accepted).
    project.run(&["viewer", "show", "999"]).fails_with_message(
        EXIT_NOT_FOUND,
        "not_found",
        "T-999",
    );
    project.run(&["viewer", "show", "T-x"]).fails_with_message(
        EXIT_USAGE,
        "validation",
        "expected KEY-<digits>, T-<digits> or <digits>",
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn viewer_update_applies_all_six_fields_and_records_one_event() {
    let project = Project::new();
    let dependency = project.add_plain("dependency", TaskStatus::Ready);
    let target = project.add_plain("target", TaskStatus::Ready);
    let version = task_version(&project, target);
    let events_before = task_events(&project, target);
    let all_before = all_events(&project);

    let data = update(
        project.data_root.path(),
        &project.id,
        json!({
            "id": target,
            "expect_version": version,
            "changes": {
                "title": "Renamed \u{fc}n\u{ef}code target",
                "body": "new body\nsecond line\n",
                "status": "in-progress",
                "priority": "P0",
                "labels": ["Needs-Human", "Viewer", "viewer"],
                "deps": [dependency],
            }
        }),
    )
    .data();
    assert_eq!(data["protocol_version"], 1);
    assert_eq!(data["id"], target);
    assert_eq!(data["status"], "in-progress");
    assert_eq!(data["version"], version + 1);
    let event_id = data["event_id"]
        .as_u64()
        .expect("a permitted change reports its event id");

    // Exactly one additional event row exists, for this task and no other.
    assert_eq!(task_version(&project, target), version + 1);
    assert_eq!(task_events(&project, target), events_before + 1);
    assert_eq!(all_events(&project), all_before + 1);

    // The written event binds the normalized values and resulting version.
    let row = project
        .conn()
        .query_one(
            "SELECT operation,resulting_version,snapshot_json FROM events WHERE event_id=$1",
            &[&(event_id as i64)],
        )
        .unwrap();
    let (operation, resulting_version, snapshot): (String, i64, String) =
        (row.get(0), row.get(1), row.get(2));
    assert_eq!(operation, "update");
    assert_eq!(resulting_version as u64, version + 1);
    let snapshot: Value = serde_json::from_str(&snapshot).unwrap();
    assert_eq!(snapshot["title"], "Renamed \u{fc}n\u{ef}code target");
    assert_eq!(snapshot["body"], "new body\nsecond line\n");
    assert_eq!(snapshot["status"], "in-progress");
    assert_eq!(snapshot["version"], version + 1);
    assert_eq!(snapshot["labels"], json!(["needs-human", "viewer"]));
    assert_eq!(snapshot["deps"], json!([dependency]));

    // Reconciliation through `viewer show` and the task list agrees.
    let id_text = format!("T-{target:03}");
    let shown = project.run(&["viewer", "show", &id_text]).data();
    assert_eq!(shown["title"], "Renamed \u{fc}n\u{ef}code target");
    assert_eq!(shown["body"], "new body\nsecond line\n");
    assert_eq!(shown["status"], "in-progress");
    assert_eq!(shown["priority"], "P0");
    assert_eq!(shown["labels"], json!(["needs-human", "viewer"]));
    assert_eq!(shown["deps"], json!([dependency]));
    assert_eq!(
        project.ids(json!({"scope": "all", "query": "Renamed", "limit": 5})),
        [target]
    );
    let page = inspect(
        project.data_root.path(),
        &project.id,
        json!({"scope": "all", "limit": 5, "query": id_text}),
    )
    .data();
    assert_eq!(ids(&page), [target]);
    assert_eq!(page["items"][0]["dependency_count"], 1);
    let mut expected_detail = shown.clone();
    expected_detail.as_object_mut().unwrap().remove("command");
    assert_eq!(data["task_state"]["detail"], expected_detail);
    assert_eq!(data["task_state"]["row"], page["items"][0]);
    assert_eq!(data["task_state"]["has_dependents"], false);
    assert_eq!(
        page["items"][0]["waiting_dependency_count"], 1,
        "a nonterminal dependency makes the task wait"
    );

    // Empty arrays clear the collections; an empty body is a permitted value.
    let cleared = update(
        project.data_root.path(),
        &project.id,
        json!({
            "id": target,
            "expect_version": version + 1,
            "changes": {"labels": [], "deps": [], "body": ""}
        }),
    )
    .data();
    assert_eq!(cleared["version"], version + 2);
    let shown = project.run(&["viewer", "show", &id_text]).data();
    assert_eq!(shown["labels"], json!([]));
    assert_eq!(shown["deps"], json!([]));
    assert_eq!(shown["body"], "");
    assert_eq!(task_events(&project, target), events_before + 2);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn viewer_update_noop_and_version_conflict_write_nothing() {
    let project = Project::new();
    let id = project.add(
        "noop target",
        TaskStatus::Ready,
        Priority::P1,
        &["viewer"],
        Vec::new(),
    );
    let version = task_version(&project, id);
    let events = task_events(&project, id);
    let updated_before: i64 = project
        .conn()
        .query_one("SELECT updated_ms FROM tasks WHERE id=$1", &[&(id as i64)])
        .unwrap()
        .get(0);

    // A change set that normalizes to the stored values is a reported no-op.
    let noop = update(
        project.data_root.path(),
        &project.id,
        json!({
            "id": id,
            "expect_version": version,
            "changes": {"title": "noop target", "priority": "P1", "labels": ["VIEWER"], "deps": []}
        }),
    )
    .data();
    assert_eq!(noop["protocol_version"], 1);
    assert_eq!(noop["id"], id);
    assert_eq!(noop["status"], "todo");
    assert_eq!(noop["version"], version, "a no-op keeps the version");
    assert_eq!(noop["task_state"]["detail"]["version"], version);
    assert_eq!(noop["task_state"]["row"]["updated_ms"], updated_before);
    assert!(
        noop["event_id"].is_null(),
        "a no-op reports no event: {noop}"
    );
    assert_eq!(task_version(&project, id), version);
    assert_eq!(task_events(&project, id), events, "a no-op writes no event");
    let updated_after: i64 = project
        .conn()
        .query_one("SELECT updated_ms FROM tasks WHERE id=$1", &[&(id as i64)])
        .unwrap()
        .get(0);
    assert_eq!(
        updated_after, updated_before,
        "a no-op does not bump updated_ms"
    );

    // A stale expectation is a version conflict, distinct from stale_snapshot.
    let error = update(
        project.data_root.path(),
        &project.id,
        json!({
            "id": id,
            "expect_version": version + 7,
            "changes": {"title": "must not land"}
        }),
    )
    .fails(EXIT_CONFLICT_OR_STALE, "version_conflict");
    assert_eq!(
        error["conflict"],
        json!({"expected": version + 7, "current": version})
    );
    assert_eq!(task_title(&project, id), "noop target");
    assert_eq!(task_version(&project, id), version);
    assert_eq!(task_events(&project, id), events);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn large_optional_state_does_not_refuse_the_write() {
    let project = Project::new();
    let large = project.add_body("large body", &"x".repeat(1024 * 1024), TaskStatus::Ready);
    let result = project
        .run(&[
            "update",
            &large.to_string(),
            "--expect-version",
            "1",
            "--title",
            "still valid",
        ])
        .data();
    assert_eq!(result["version"], 2);
    assert!(
        result.get("task_state").is_none(),
        "oversized optional state falls back instead of refusing a valid write"
    );
    assert_eq!(task_title(&project, large), "still valid");
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn viewer_update_validation_errors_write_nothing() {
    let project = Project::new();
    let id = project.add_plain("valid task", TaskStatus::Ready);
    let version = task_version(&project, id);
    let events = task_events(&project, id);
    let all = all_events(&project);

    let long_title = "x".repeat(501);
    let long_body = "y".repeat(1_048_577);
    let many_labels: Vec<String> = (0..33).map(|index| format!("label-{index}")).collect();

    let rejected = vec![
        (
            json!({"id": id, "expect_version": version, "changes": {"title": ""}}),
            EXIT_USAGE,
            "validation",
            "the title is empty",
        ),
        (
            json!({"id": id, "expect_version": version, "changes": {"title": long_title}}),
            EXIT_USAGE,
            "validation",
            "the limit is 500",
        ),
        (
            json!({"id": id, "expect_version": version, "changes": {"body": long_body}}),
            EXIT_USAGE,
            "validation",
            "the limit is 1048576",
        ),
        (
            json!({"id": id, "expect_version": version, "changes": {"labels": ["has space"]}}),
            EXIT_USAGE,
            "validation",
            "labels must contain 1-64 ASCII letters",
        ),
        (
            json!({"id": id, "expect_version": version, "changes": {"labels": many_labels}}),
            EXIT_USAGE,
            "validation",
            "at most 32 labels",
        ),
        (
            json!({"id": id, "expect_version": version, "changes": {"deps": [id]}}),
            EXIT_USAGE,
            "validation",
            "lists itself as a dependency",
        ),
        (
            json!({"id": id, "expect_version": version, "changes": {"deps": [2, 2]}}),
            EXIT_USAGE,
            "validation",
            "lists dependency 2 more than once",
        ),
        (
            json!({"id": id, "expect_version": version, "changes": {"deps": [9999]}}),
            EXIT_USAGE,
            "validation",
            "depends on T-9999, which does not exist in this project",
        ),
        (
            json!({"id": id, "expect_version": version, "changes": {"deps": [-1]}}),
            EXIT_USAGE,
            "usage",
            "'deps' items must be whole numbers that are zero or greater",
        ),
        (
            json!({"id": id, "expect_version": version, "changes": {}}),
            EXIT_USAGE,
            "usage",
            "the changes object is empty",
        ),
        (
            json!({"id": id, "expect_version": version}),
            EXIT_USAGE,
            "usage",
            "missing the required field 'changes'",
        ),
        (
            json!({"id": id, "expect_version": version, "changes": null}),
            EXIT_USAGE,
            "usage",
            "the viewer request must be a JSON object, found null",
        ),
        (
            json!({"id": id, "changes": {"title": "x"}}),
            EXIT_USAGE,
            "usage",
            "missing the required field 'expect_version'",
        ),
        (
            json!({"expect_version": version, "changes": {"title": "x"}}),
            EXIT_USAGE,
            "usage",
            "missing the required field 'id'",
        ),
        (
            json!({"id": 0, "expect_version": version, "changes": {"title": "x"}}),
            EXIT_USAGE,
            "usage",
            "'id' must be a positive whole number",
        ),
        (
            json!({"id": id, "expect_version": 0, "changes": {"title": "x"}}),
            EXIT_USAGE,
            "usage",
            "'expect_version' must be a positive whole number",
        ),
        (
            json!({"id": id, "expect_version": version, "changes": {"title": "x", "rules": "no"}}),
            EXIT_USAGE,
            "usage",
            "unknown viewer request field 'rules'",
        ),
        (
            json!({"id": id, "expect_version": version, "changes": {"status": "finished"}}),
            EXIT_USAGE,
            "usage",
            "'status' has the unsupported value 'finished'",
        ),
    ];

    for (document, exit, code, needle) in rejected {
        update(project.data_root.path(), &project.id, document)
            .fails_with_message(exit, code, needle);
    }

    assert_eq!(task_title(&project, id), "valid task");
    assert_eq!(task_version(&project, id), version);
    assert_eq!(task_events(&project, id), events);
    assert_eq!(all_events(&project), all);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn to_verify_status_is_filterable_sorted_and_satisfies_runnable_readiness() {
    let project = Project::new();
    let draft = project.add_plain("draft", TaskStatus::Backlog);
    let blocked = project.add_plain("blocked", TaskStatus::Blocked);
    let verify = project.add_plain("awaiting gate", TaskStatus::ToVerify);
    let progress = project.add_plain("progress", TaskStatus::InProgress);
    let dependent = project.add(
        "dependent",
        TaskStatus::Ready,
        Priority::P2,
        &[],
        vec![verify],
    );
    let query = |document: Value| ids(&project.tasks(document));

    assert_eq!(
        query(json!({"statuses": ["to-verify"], "sort": "id"})),
        [verify],
        "to-verify is open and filterable"
    );
    assert_eq!(
        query(json!({"sort": "status", "direction": "asc", "limit": 200})),
        [draft, dependent, progress, verify, blocked],
        "status order is draft, todo, in-progress, to-verify, blocked"
    );
    assert_eq!(
        query(json!({"readiness": "runnable", "sort": "id"})),
        [progress, dependent],
        "a to-verify prerequisite satisfies runnable readiness"
    );
    assert_eq!(
        query(json!({"readiness": "waiting", "sort": "id"})),
        [dependent],
        "it still counts as waiting, because completion stays blocked"
    );
    let item = project.tasks(json!({"statuses": ["to-verify"]}))["items"][0].clone();
    assert_eq!(item["status"], "to-verify");
    assert_eq!(item["verifying_dependency_count"], 0);
    let row = project.tasks(json!({"statuses": ["todo"]}))["items"][0].clone();
    assert_eq!(row["id"], dependent);
    assert_eq!(row["waiting_dependency_count"], 1);
    assert_eq!(row["verifying_dependency_count"], 1);

    // The completion guard reaches the viewer as structured data, exit 2.
    let refused = update(
        project.data_root.path(),
        &project.id,
        json!({"id": dependent, "expect_version": 1, "changes": {"status": "done"}}),
    );
    let error = refused.fails(2, "validation");
    assert_eq!(
        error["open_prerequisites"],
        json!({
            "task": dependent,
            "task_display_id": format!("T-{dependent:03}"),
            "prerequisites": [{
                "id": verify,
                "display_id": format!("T-{verify:03}"),
                "status": "to-verify"
            }]
        })
    );
    assert_eq!(task_version(&project, dependent), 1);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn cancelled_prerequisite_withholds_readiness_and_counts_as_waiting() {
    let project = Project::new();
    let cancelled = project.add_plain("dropped", TaskStatus::Cancelled);
    let finished = project.add_plain("finished", TaskStatus::Done);
    let dependent = project.add(
        "dependent",
        TaskStatus::Ready,
        Priority::P2,
        &[],
        vec![cancelled, finished],
    );
    let free = project.add_plain("free", TaskStatus::Ready);
    let query = |document: Value| ids(&project.tasks(document));

    // spec.md: cancelled prerequisites remain unsatisfied for readiness.
    assert_eq!(
        query(json!({"readiness": "runnable", "sort": "id"})),
        [free],
        "a cancelled prerequisite withholds runnable readiness"
    );
    assert_eq!(
        query(json!({"readiness": "waiting", "sort": "id"})),
        [dependent],
        "the task is waiting, so one of the two filters shows it"
    );
    let row = project.tasks(json!({"statuses": ["todo"], "sort": "id"}))["items"][0].clone();
    assert_eq!(row["id"], dependent);
    assert_eq!(row["dependency_count"], 2);
    assert_eq!(row["waiting_dependency_count"], 1);
    assert_eq!(row["verifying_dependency_count"], 0);
    let blocking = row["waiting_dependency_count"].as_u64().unwrap()
        - row["verifying_dependency_count"].as_u64().unwrap();
    assert_eq!(blocking, 1, "the cancelled prerequisite blocks starting");

    // The done guard is unchanged: a cancelled prerequisite never refuses done.
    let data = update(
        project.data_root.path(),
        &project.id,
        json!({"id": dependent, "expect_version": 1, "changes": {"status": "done"}}),
    )
    .data();
    assert_eq!(data["status"], "done");
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn a_terminal_dependent_reports_zero_waiting_and_verifying_counts() {
    // A done or cancelled task has nothing left pending, whatever its
    // prerequisites' statuses are, so its own row never reads as waiting.
    let project = Project::new();
    let cancelled_prereq = project.add_plain("dropped", TaskStatus::Cancelled);
    let verify_prereq = project.add_plain("awaiting gate", TaskStatus::ToVerify);
    let done_dependent = project.add(
        "done dependent",
        TaskStatus::Done,
        Priority::P2,
        &[],
        vec![cancelled_prereq, verify_prereq],
    );
    let cancelled_dependent = project.add(
        "cancelled dependent",
        TaskStatus::Cancelled,
        Priority::P2,
        &[],
        vec![cancelled_prereq, verify_prereq],
    );

    let rows = project.tasks(json!({
        "scope": "all",
        "statuses": ["done", "cancelled"],
        "sort": "id",
        "limit": 200,
    }));
    let row = |id: u64| {
        rows["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap_or_else(|| panic!("row {id} missing from {rows}"))
            .clone()
    };

    for id in [done_dependent, cancelled_dependent] {
        let row = row(id);
        assert_eq!(row["dependency_count"], 2, "row {id}: {row}");
        assert_eq!(
            row["waiting_dependency_count"], 0,
            "a terminal task reports no waiting prerequisites: row {id}: {row}"
        );
        assert_eq!(
            row["verifying_dependency_count"], 0,
            "a terminal task reports no verifying prerequisites: row {id}: {row}"
        );
    }

    // An open task with the same prerequisites still reports them normally.
    let open_dependent = project.add(
        "open dependent",
        TaskStatus::Ready,
        Priority::P2,
        &[],
        vec![cancelled_prereq, verify_prereq],
    );
    let open_row = project.tasks(json!({"statuses": ["todo"], "sort": "id"}))["items"][0].clone();
    assert_eq!(open_row["id"], open_dependent);
    assert_eq!(open_row["waiting_dependency_count"], 2);
    assert_eq!(open_row["verifying_dependency_count"], 1);
}

// Fixed IDs make substring and tie-break assertions independent of random UUIDs.
fn catalog<const N: usize>(data_root: &Path, entries: [(&str, &[&str]); N]) -> (Host, [Uuid; N]) {
    let ids = std::array::from_fn(|i| Uuid::from_bytes([0xaa + i as u8; 16]));
    let host = Host::with_seed(data_root, |db| {
        for (index, (name, statuses)) in entries.iter().enumerate() {
            support::hosted::insert_project(db, ids[index], None, name);
            let pid = ids[index].to_string();
            for (i, status) in statuses.iter().enumerate() {
                let stamp = (index as i64 + 1) * 1000;
                db.execute(
                    "INSERT INTO tasks VALUES ($1,$2,'test','body',$3,1,$4,$4,'P2')",
                    &[&pid, &(i as i64 + 1), status, &stamp],
                )
                .unwrap();
            }
            db.execute(
                "UPDATE project SET next_task_number=$1 WHERE project_id=$2",
                &[&(statuses.len() as i64 + 1), &pid],
            )
            .unwrap();
        }
    });
    (host, ids)
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn projects_state_filters_follow_the_documented_meaning() {
    let data_root = tempfile::tempdir().unwrap();
    let (host, [empty, cancelled_only, mixed, finished, waiting]) = catalog(
        data_root.path(),
        [
            ("empty", &[]),
            ("cancelled", &["cancelled", "cancelled"]),
            (
                "mixed",
                &[
                    "draft",
                    "in-progress",
                    "todo",
                    "blocked",
                    "done",
                    "done",
                    "done",
                    "done",
                    "cancelled",
                    "cancelled",
                ],
            ),
            ("finished", &["done", "cancelled"]),
            ("waiting", &["todo", "in-progress"]),
        ],
    );
    host.schema
        .connect()
        .execute(
            "INSERT INTO dependencies VALUES ($1,2,1)",
            &[&waiting.to_string()],
        )
        .unwrap();
    let all = projects(data_root.path(), json!({"state": "all", "limit": 200})).data();
    assert_eq!(all["total_count"], 5);

    let empty_state = projects(data_root.path(), json!({"state": "empty"})).data();
    assert_eq!(sorted_project_ids(&empty_state), vec![empty.to_string()]);

    let complete = projects(data_root.path(), json!({"state": "complete"})).data();
    assert_eq!(
        sorted_project_ids(&complete),
        vec![finished.to_string()],
        "an all-cancelled project is not complete"
    );

    let has_open = projects(data_root.path(), json!({"state": "has-open"})).data();
    let mut expected = vec![mixed.to_string(), waiting.to_string()];
    expected.sort();
    assert_eq!(sorted_project_ids(&has_open), expected);

    let has_blocked = projects(data_root.path(), json!({"state": "has-blocked"})).data();
    assert_eq!(sorted_project_ids(&has_blocked), vec![mixed.to_string()]);

    let unavailable = projects(data_root.path(), json!({"state": "unavailable"})).data();
    assert_eq!(unavailable["total_count"], 0);

    let items = all["items"].as_array().unwrap();
    let find = |id: &Uuid| {
        items
            .iter()
            .find(|item| item["project_id"] == id.to_string())
            .unwrap()
    };

    let mixed_stats = &find(&mixed)["stats"];
    assert_eq!(mixed_stats["total"], 10);
    assert_eq!(mixed_stats["open"], 4);
    assert_eq!(mixed_stats["blocked"], 1);
    assert_eq!(mixed_stats["done"], 4);
    assert_eq!(mixed_stats["cancelled"], 2);
    assert_eq!(
        mixed_stats["progress_percent"].as_f64().unwrap(),
        50.0,
        "10 total, 2 cancelled and 4 done is exactly 50.0%"
    );

    let empty_stats = &find(&empty)["stats"];
    assert_eq!(empty_stats["total"], 0);
    assert!(empty_stats["started_ms"].is_null());
    assert!(empty_stats["last_write_ms"].is_null());
    assert!(empty_stats["progress_percent"].is_null());

    let cancelled_stats = &find(&cancelled_only)["stats"];
    assert_eq!(cancelled_stats["total"], 2);
    assert_eq!(cancelled_stats["open"], 0);
    assert!(
        cancelled_stats["progress_percent"].is_null(),
        "an all-cancelled project is not 100% progress"
    );

    let waiting_stats = &find(&waiting)["stats"];
    assert_eq!(waiting_stats["open"], 2);
    assert_eq!(
        waiting_stats["blocked"], 0,
        "dependency waiting alone is not an explicit blocked status"
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn projects_query_matches_pipe_separated_alternatives() {
    let data_root = tempfile::tempdir().unwrap();

    let (_host, [ai, semantics, other]) = catalog(
        data_root.path(),
        [
            ("DelphiAiKit", &[]),
            ("delphi-semantics", &[]),
            ("Other project", &[]),
        ],
    );
    let matched = |query: &str| -> Vec<String> {
        let mut ids =
            project_ids(&projects(data_root.path(), json!({"query": query, "limit": 200})).data());
        ids.sort();
        ids
    };
    let mut expected = vec![ai.to_string(), semantics.to_string()];
    expected.sort();
    for query in [
        "delphiai|semantic",
        " DELPHIAI | semantic ",
        "|delphiai||semantic|",
    ] {
        assert_eq!(matched(query), expected, "query: {query}");
    }
    assert_eq!(matched("semantic|semantics"), vec![semantics.to_string()]);
    assert_eq!(matched("missing|Other project"), vec![other.to_string()]);
    assert!(matched("missing|absent").is_empty());
    assert!(matched("||").is_empty());
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn projects_query_matches_literal_characters_and_case() {
    let data_root = tempfile::tempdir().unwrap();

    let (_host, [percent, plain, upper, lower, unicode, underscore, plain_b, quote]) = catalog(
        data_root.path(),
        [
            ("100% Done", &[]),
            ("100 Done", &[]),
            ("Alpha", &[]),
            ("alpha", &[]),
            ("Zażółć", &[]),
            ("a_b", &[]),
            ("axb", &[]),
            ("O'Brien", &[]),
        ],
    );
    let matched = |query: &str| -> Vec<String> {
        sorted_project_ids(
            &projects(data_root.path(), json!({"query": query, "limit": 200})).data(),
        )
    };
    let sorted = |ids: Vec<Uuid>| {
        let mut ids = ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        ids.sort();
        ids
    };

    assert_eq!(matched("100%"), sorted(vec![percent]));
    assert_eq!(matched("100"), sorted(vec![percent, plain]));
    assert_eq!(matched("%"), sorted(vec![percent]), "% stays literal");

    assert_eq!(matched("_"), sorted(vec![underscore]), "_ stays literal");
    assert_eq!(matched("a_b"), sorted(vec![underscore]), "_ stays literal");
    assert_eq!(matched("axb"), sorted(vec![plain_b]));
    assert_eq!(matched("ALPHA"), sorted(vec![upper, lower]));
    assert_eq!(matched("zażółć"), sorted(vec![unicode]));
    assert_eq!(
        matched("ZAŻÓŁĆ"),
        Vec::<String>::new(),
        "non-ASCII case is matched exactly"
    );
    assert_eq!(matched("o'brien"), sorted(vec![quote]));
    assert_eq!(matched("  Alpha  "), sorted(vec![upper, lower]));
    let fragment = &plain_b.to_string()[..8];
    assert_eq!(
        matched(fragment),
        sorted(vec![plain_b]),
        "UUID is searchable"
    );
    assert_eq!(matched("").len(), 8);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn projects_sort_keys_both_directions_with_uuid_tie_break() {
    let root = tempfile::tempdir().unwrap();
    let (_host, ids) = catalog(
        root.path(),
        [
            ("b-one", &["todo", "blocked", "done"]),
            ("a-two", &["done", "done"]),
            ("alpha", &["cancelled"]),
            ("d-four", &[]),
        ],
    );
    let [b, a, c, d] = ids.map(|id| id.to_string());
    let by_name = vec![a.clone(), c.clone(), b.clone(), d.clone()];
    let by_stat = vec![d.clone(), c.clone(), a.clone(), b.clone()];
    let by_stamp = vec![b.clone(), a.clone(), c.clone(), d.clone()];
    let mut stamp_desc = by_stamp.clone();
    stamp_desc[..3].reverse();
    let mut name_desc = by_name.clone();
    name_desc.reverse();
    let mut stat_desc = by_stat.clone();
    stat_desc.reverse();
    let tied_zero = vec![a.clone(), c.clone(), d.clone()];
    let open_asc = tied(vec![tied_zero.clone(), vec![b.clone()]]);
    let open_desc = tied(vec![vec![b.clone()], tied_zero]);
    let progress_desc = vec![a.clone(), b, c, d];
    for (sort, asc, desc) in [
        ("name", &by_name, &name_desc),
        ("total", &by_stat, &stat_desc),
        ("open", &open_asc, &open_desc),
        ("blocked", &open_asc, &open_desc),
        ("started", &by_stamp, &stamp_desc),
        ("last-write", &by_stamp, &stamp_desc),
        ("progress", &by_stamp, &progress_desc),
    ] {
        for (direction, expected) in [("asc", asc), ("desc", desc)] {
            let data = projects(
                root.path(),
                json!({"state":"all","sort":sort,"direction":direction}),
            )
            .data();
            assert_eq!(project_ids(&data), *expected, "{sort} {direction}");
        }
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn projects_snapshot_is_stable_until_the_catalog_or_bindings_change() {
    let data_root = tempfile::tempdir().unwrap();
    let (_host, [first, _, third]) = catalog(
        data_root.path(),
        [("first", &["todo"]), ("second", &[]), ("third", &["done"])],
    );
    let page = projects(data_root.path(), json!({"limit": 1})).data();
    assert_eq!(page["total_count"], 3);
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["has_more"], true);
    assert_eq!(page["next_offset"], 1);
    let token = page["snapshot"].as_str().unwrap().to_string();
    let wrapped: Value = serde_json::from_str(token.strip_prefix("remote:").unwrap()).unwrap();
    let decoded = decode_token(wrapped["server"].as_str().unwrap());
    assert_eq!(wrapped["bindings"].as_str().unwrap().len(), 64);
    assert_eq!(decoded["v"], 1);
    assert_eq!(decoded["kind"], "projects");
    assert_eq!(
        decoded["params"],
        json!({"query": "", "state": "all", "sort": "name", "direction": "asc"})
    );
    assert_eq!(decoded["catalog"].as_str().unwrap().len(), 64);

    // Sample times stay out of the digest, so an identical request reuses it.
    let repeat = projects(data_root.path(), json!({"limit": 1})).data();
    assert_eq!(repeat["snapshot"], token);

    // A valid token continues the catalog and keeps the bound count.
    let continued = projects(
        data_root.path(),
        json!({"limit": 1, "offset": 1, "snapshot": token}),
    )
    .data();
    assert_eq!(continued["total_count"], 3);
    assert_eq!(continued["next_offset"], 2);
    assert_eq!(continued["snapshot"], token);
    assert_eq!(continued["items"].as_array().unwrap().len(), 1);

    // The same token with a different query is stale.
    projects(
        data_root.path(),
        json!({"limit": 1, "query": "second", "snapshot": token}),
    )
    .fails_with_message(
        EXIT_CONFLICT_OR_STALE,
        "stale_snapshot",
        "changed since this page",
    );

    // A malformed token is stale as well and reports no items.
    let stale = projects(data_root.path(), json!({"snapshot": "not-a-token"}));
    stale.fails_with_message(
        EXIT_CONFLICT_OR_STALE,
        "stale_snapshot",
        "invalid remote project snapshot",
    );
    assert!(stale.stdout.trim().is_empty());

    let body = write_request(data_root.path(), "task.md", "body");
    spawn(
        &viewer_args(
            data_root.path(),
            Some(&third.to_string()),
            &[
                "create",
                "--title",
                "extra",
                "--body-file",
                body.to_str().unwrap(),
            ],
        ),
        None,
    )
    .ok();
    projects(
        data_root.path(),
        json!({"limit":1,"offset":1,"snapshot":token}),
    )
    .fails_with_message(
        EXIT_CONFLICT_OR_STALE,
        "stale_snapshot",
        "project catalog or query changed",
    );
    let page = projects(data_root.path(), json!({"limit":1})).data();
    bind_root(data_root.path(), "other-path", &first);
    projects(
        data_root.path(),
        json!({"limit":1,"offset":1,"snapshot":page["snapshot"]}),
    )
    .fails_with_message(EXIT_CONFLICT_OR_STALE, "stale_snapshot", "bindings changed");
    let matches = projects(data_root.path(), json!({"query":"absent|OTHER-PATH"})).data();
    assert_eq!(project_ids(&matches), [first.to_string()]);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn archived_projects_reappear_on_a_new_task_event() {
    let project = Project::new();
    project.add_plain("first", TaskStatus::Ready);
    let id = Uuid::new_v4().to_string();
    project
        .run(&["viewer", "archive", "--request-id", &id])
        .ok();
    project.run(&["viewer", "acknowledge", &id]).ok();
    let visible = |state: &str| {
        project_ids(&projects(project.data_root.path(), json!({"state":state})).data())
    };
    for state in [
        "all",
        "active",
        "has-open",
        "empty",
        "complete",
        "has-blocked",
        "unavailable",
    ] {
        assert!(visible(state).is_empty(), "{state}");
    }
    assert_eq!(visible("archived"), [project.id_text()]);
    project.add_plain("second", TaskStatus::Ready);
    assert_eq!(visible("active"), [project.id_text()]);
    assert!(visible("archived").is_empty());
}
