#![cfg(feature = "server")]
mod support;
use std::fs;
use std::process::Command;
use support::hosted::{insert_project, Host};
use support::pg::Schema;
use support::temp::TempDir;
use uuid::Uuid;

fn setup(temp: &TempDir) -> (Host, Uuid, std::path::PathBuf) {
    let id = Uuid::new_v4();
    let host = Host::new(temp.path(), id);
    let work = temp.path().join("work");
    fs::create_dir_all(&work).expect("work");
    (host, id, work)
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
    let temp = TempDir::new();
    let (host, id, work) = setup(&temp);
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
    let mut codes = run_together([first, second]);
    codes.sort_unstable();
    assert_eq!(codes, [0, 4]);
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
    let temp = TempDir::new();
    let (host, id, work) = setup(&temp);
    create_eight(&host, id, &work, [&temp; 8]);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn concurrent_profiles_commit_eight_distinct_writes() {
    let roots = std::array::from_fn::<_, 8, _>(|_| TempDir::new());
    let paths = roots.each_ref().map(TempDir::path);
    let id = Uuid::new_v4();
    let mut schema = Schema::new(paths[0]);
    insert_project(&mut schema.0, id, None, "Concurrent");
    let host = Host::enroll_clients(schema, &paths).unwrap();
    create_eight(&host, id, paths[0], roots.each_ref());
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn busy_profile_reports_unsent_write_without_creating_a_receipt() {
    let temp = TempDir::new();
    let (host, id, work) = setup(&temp);
    fs::write(work.join("body.md"), "body").unwrap();
    let store = tasks_cli::remote::pending::PendingStore::new(temp.path()).unwrap();
    let _guard = store.lock().unwrap();
    let output = cli(&temp, &id, &work)
        .args([
            "--format",
            "json",
            "create",
            "--title",
            "busy",
            "--body-file",
            "body.md",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    let error: serde_json::Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], "lock_timeout");
    assert_eq!(host.gateway.requests(), 0);
    assert!(store.list().unwrap().is_empty());
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("not sent"), "{message}");
    assert!(message.contains("tasks remote pending"), "{message}");
}

fn run_together<const N: usize>(commands: [Command; N]) -> [i32; N] {
    // Even on a spawn or assertion failure, reap every other process before
    // dropping the proxy, schema or client directories.
    std::thread::scope(|scope| {
        let workers = commands.map(|mut command| scope.spawn(move || command.status()));
        workers.map(|worker| {
            worker
                .join()
                .unwrap()
                .expect("CLI status")
                .code()
                .expect("CLI exit")
        })
    })
}

fn create_eight(host: &Host, id: Uuid, work: &std::path::Path, roots: [&TempDir; 8]) {
    let body = work.join("body.md");
    fs::write(&body, "body").expect("body");
    let commands = std::array::from_fn(|index| {
        let mut command = cli(roots[index], &id, work);
        command.args([
            "create",
            "--title",
            &format!("task-{index}"),
            "--body-file",
            body.to_str().unwrap(),
        ]);
        command
    });
    assert_eq!(run_together(commands), [0; 8]);
    let mut db = host.schema.connect();
    let ids = db
        .query("SELECT id FROM tasks WHERE status='draft'", &[])
        .unwrap()
        .into_iter()
        .map(|r| r.get::<_, i64>(0))
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(ids.len(), 8);
    assert_eq!(ids.iter().min(), Some(&1));
    assert_eq!(ids.iter().max(), Some(&8));
    let counts = db
        .query_one(
            "SELECT (SELECT count(*) FROM events), count(*), count(DISTINCT installation_id)
         FROM mutation_receipts WHERE status=200",
            &[],
        )
        .unwrap();
    assert_eq!(counts.get::<_, i64>(0), 8);
    assert_eq!(counts.get::<_, i64>(1), 8);
    let clients = roots
        .map(TempDir::path)
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(counts.get::<_, i64>(2), clients.len() as i64);
}
