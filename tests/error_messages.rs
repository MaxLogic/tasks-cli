#![cfg(feature = "server")]
//! One test per error class: every message must name what failed, what was
//! found, and what to do next.

mod support;
use std::fs;
use std::path::Path;
use std::process::Output;

use uuid::Uuid;

fn run(args: &[&str], cwd: Option<&Path>) -> Output {
    let mut command = support::process::command(env!("CARGO_BIN_EXE_tasks"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command.args(args);
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    command.output().expect("CLI")
}

fn error_message(output: &Output) -> String {
    let value: serde_json::Value =
        serde_json::from_slice(&output.stderr).expect("structured JSON error");
    value["error"]["message"]
        .as_str()
        .expect("error message")
        .to_string()
}

fn error_code(output: &Output) -> String {
    let value: serde_json::Value =
        serde_json::from_slice(&output.stderr).expect("structured JSON error");
    value["error"]["code"]
        .as_str()
        .expect("error code")
        .to_string()
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn io_errors_name_the_operation_and_the_path() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let project = Uuid::new_v4();
    let _host = support::hosted::Host::new(temp.path(), project);
    let missing = temp.path().join("missing-body.md");
    let project_text = project.to_string();
    let output = run(
        &[
            "--format=json",
            "--data-root",
            temp.path().to_str().expect("UTF-8 root"),
            "--project",
            &project_text,
            "create",
            "--title",
            "A task",
            "--body-file",
            missing.to_str().expect("UTF-8 path"),
        ],
        None,
    );
    assert_eq!(output.status.code(), Some(6));
    assert_eq!(error_code(&output), "io");
    let message = error_message(&output);
    assert!(message.contains("cannot read"), "{message}");
    assert!(
        message.contains(missing.to_str().expect("UTF-8 path")),
        "{message}"
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn corrupt_registry_names_the_file_and_the_recovery_action() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let data = temp.path().join("data");
    fs::create_dir_all(&data).expect("data root");
    let _host = support::hosted::Host::with_seed(&data, |_| {});
    let registry = data.join("registry.json");
    fs::write(&registry, b"{ this is not json").expect("corrupt registry");
    let cwd = temp.path().join("cwd");
    fs::create_dir_all(&cwd).expect("working directory");
    let output = run(
        &[
            "--format=json",
            "--data-root",
            data.to_str().expect("UTF-8 data root"),
            "list",
        ],
        Some(&cwd),
    );
    assert_eq!(output.status.code(), Some(6));
    assert_eq!(error_code(&output), "registry");
    let message = error_message(&output);
    assert!(
        message.contains(registry.to_str().expect("UTF-8 registry")),
        "{message}"
    );
    assert!(message.contains("not valid JSON"), "{message}");
    assert!(message.contains("tasks init"), "{message}");
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn version_conflicts_name_the_expected_and_current_versions() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let project = Uuid::new_v4();
    let _host = support::hosted::Host::new(temp.path(), project);
    let body = temp.path().join("body.md");
    fs::write(&body, "body").expect("body file");
    let project_text = project.to_string();
    let root_text = temp.path().to_str().expect("UTF-8 root");
    let body_text = body.to_str().expect("UTF-8 body");
    let created = run(
        &[
            "--format=json",
            "--data-root",
            root_text,
            "--project",
            &project_text,
            "create",
            "--title",
            "first",
            "--body-file",
            body_text,
        ],
        None,
    );
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let updated = run(
        &[
            "--format=json",
            "--data-root",
            root_text,
            "--project",
            &project_text,
            "update",
            "T-1",
            "--expect-version",
            "1",
            "--title",
            "second",
        ],
        None,
    );
    assert!(
        updated.status.success(),
        "{}",
        String::from_utf8_lossy(&updated.stderr)
    );
    let conflict = run(
        &[
            "--format=json",
            "--data-root",
            root_text,
            "--project",
            &project_text,
            "update",
            "T-1",
            "--expect-version",
            "1",
            "--title",
            "third",
        ],
        None,
    );
    assert_eq!(conflict.status.code(), Some(4));
    assert_eq!(error_code(&conflict), "version_conflict");
    let envelope: serde_json::Value = serde_json::from_slice(&conflict.stderr).unwrap();
    assert_eq!(envelope["error"]["conflict"]["expected"], 1);
    assert_eq!(envelope["error"]["conflict"]["current"], 2);
    let message = error_message(&conflict);
    assert!(message.contains("expected 1"), "{message}");
    assert!(message.contains("current 2"), "{message}");
    assert!(message.contains("re-read the task"), "{message}");
}
