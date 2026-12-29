#![cfg(feature = "server")]
mod support;
use std::fs;
use std::process::Command;
use support::hosted::Host;
use tempfile::TempDir;
use uuid::Uuid;

fn setup() -> (Host, TempDir, Uuid, std::path::PathBuf) {
    let temp = tempfile::tempdir().expect("temporary directory");
    let id = Uuid::new_v4();
    let host = Host::new(temp.path(), id);
    let work = temp.path().join("work");
    fs::create_dir_all(&work).expect("work");
    (host, temp, id, work)
}

fn cli(temp: &TempDir, id: &Uuid, work: &std::path::Path) -> Command {
    let mut command = support::process::command(env!("CARGO_BIN_EXE_tasks"));
    command
        .arg("--data-root")
        .arg(temp.path())
        .arg("--project")
        .arg(id.to_string())
        .current_dir(work);
    command
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn same_version_subprocess_updates_have_exactly_one_winner() {
    let (host, temp, id, work) = setup();
    fs::write(work.join("body.md"), "body").unwrap();
    assert!(cli(&temp, &id, &work)
        .args(["create", "--title", "initial", "--body-file", "body.md"])
        .status()
        .unwrap()
        .success());
    let mut first = cli(&temp, &id, &work);
    first.args([
        "update",
        "T-001",
        "--expect-version",
        "1",
        "--title",
        "winner-a",
    ]);
    let mut second = cli(&temp, &id, &work);
    second.args([
        "update",
        "T-001",
        "--expect-version",
        "1",
        "--title",
        "winner-b",
    ]);
    let child_a = first.spawn().expect("first update");
    let child_b = second.spawn().expect("second update");
    let result_a = child_a.wait_with_output().expect("first result");
    let result_b = child_b.wait_with_output().expect("second result");
    let mut codes = vec![
        result_a.status.code().unwrap_or(6),
        result_b.status.code().unwrap_or(6),
    ];
    codes.sort_unstable();
    assert_eq!(codes, vec![0, 4]);
    let mut db = host.schema.connect();
    let task = db
        .query_one("SELECT title,version FROM tasks WHERE id=1", &[])
        .unwrap();
    assert_eq!(task.get::<_, i64>("version"), 2);
    assert!(matches!(
        task.get::<_, &str>("title"),
        "winner-a" | "winner-b"
    ));
    let events: i64 = db
        .query_one("SELECT count(*) FROM events WHERE task_id=1", &[])
        .unwrap()
        .get(0);
    assert_eq!(events, 2);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn concurrent_subprocess_creates_receive_unique_ids() {
    let (host, temp, id, work) = setup();
    let body = temp.path().join("body.md");
    fs::write(&body, "body").expect("body");
    let mut children = Vec::new();
    for index in 0..8 {
        let mut command = cli(&temp, &id, &work);
        command.args([
            "create",
            "--title",
            &format!("task-{index}"),
            "--body-file",
            body.to_str().unwrap(),
        ]);
        children.push(command.spawn().expect("create child"));
    }
    for child in children {
        assert_eq!(
            child
                .wait_with_output()
                .expect("create result")
                .status
                .code(),
            Some(0)
        );
    }
    let ids = host
        .schema
        .connect()
        .query("SELECT id FROM tasks WHERE status='draft'", &[])
        .unwrap()
        .into_iter()
        .map(|r| r.get::<_, i64>(0))
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(ids.len(), 8);
    assert_eq!(ids.iter().min(), Some(&1));
    assert_eq!(ids.iter().max(), Some(&8));
}
