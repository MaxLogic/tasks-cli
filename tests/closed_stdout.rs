#![cfg(feature = "server")]
//! A reader that closes stdout early (`tasks show 1 | head`) ends the command
//! quietly: exit 0, nothing on stderr, no panic (Sentry TASKS-CLI-1).

mod support;
use std::{fs, path::Path, process::Output};
use uuid::Uuid;

/// Runs the CLI with stdout connected to a pipe whose read end is already
/// closed, so the first write fails deterministically with a broken pipe.
fn run_with_closed_stdout(root: &Path, project: &Uuid, args: &[&str]) -> Output {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    support::process::command(env!("CARGO_BIN_EXE_tasks"))
        .args(["--data-root", root.to_str().unwrap()])
        .args(["--project", &project.to_string()])
        .args(args)
        .env_remove("TASKS_WINDOWS_EXE")
        .env_remove("TASKS_PROJECT")
        .stdout(writer)
        .output()
        .unwrap()
}

#[track_caller]
fn assert_quiet_success(output: &Output, args: &[&str]) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("panicked"),
        "{args:?} panicked on a closed stdout: {stderr}"
    );
    assert_eq!(output.status.code(), Some(0), "{args:?}: {stderr}");
    assert!(stderr.is_empty(), "{args:?} wrote to stderr: {stderr}");
}

struct Fixture {
    _host: support::hosted::Host,
    root: tempfile::TempDir,
    id: Uuid,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let host = support::hosted::Host::new(root.path(), id);
        fs::write(root.path().join("body.md"), "body text").unwrap();
        Self {
            _host: host,
            root,
            id,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        run_with_closed_stdout(self.root.path(), &self.id, args)
    }

    fn body(&self) -> String {
        self.root.path().join("body.md").display().to_string()
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn reads_end_quietly_when_the_reader_closed_stdout() {
    let f = Fixture::new();
    let body = f.body();
    let create = ["create", "--title", "one", "--body-file", body.as_str()];
    assert_quiet_success(&f.run(&create), &create);
    for format in ["text", "json"] {
        for command in [&["show", "1"][..], &["list", "--open"][..]] {
            let mut args = vec!["--format", format];
            args.extend_from_slice(command);
            assert_quiet_success(&f.run(&args), &args);
        }
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn a_mutation_still_commits_when_the_reader_closed_stdout() {
    let f = Fixture::new();
    let body = f.body();
    let args = [
        "--format",
        "json",
        "create",
        "--title",
        "kept",
        "--body-file",
        body.as_str(),
    ];
    assert_quiet_success(&f.run(&args), &args);
    let shown = support::process::command(env!("CARGO_BIN_EXE_tasks"))
        .args(["--data-root", f.root.path().to_str().unwrap()])
        .args([
            "--project",
            &f.id.to_string(),
            "--format",
            "json",
            "show",
            "1",
        ])
        .env_remove("TASKS_WINDOWS_EXE")
        .env_remove("TASKS_PROJECT")
        .output()
        .unwrap();
    assert!(
        shown.status.success(),
        "{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    let shown: serde_json::Value = serde_json::from_slice(&shown.stdout).unwrap();
    assert_eq!(shown["data"]["title"], "kept");
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn help_ends_quietly_when_the_reader_closed_stdout() {
    let f = Fixture::new();
    assert_quiet_success(&f.run(&["--help"]), &["--help"]);
}
