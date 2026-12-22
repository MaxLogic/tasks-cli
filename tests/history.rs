mod support;
use serde_json::Value;
use std::process::Command;
use tasks_cli::model::TaskStatus;
use tasks_cli::store::{create_project_db, Store};
use tempfile::TempDir;
use uuid::Uuid;

fn cli(binary: &str) -> Command {
    let mut command = support::process::command(binary);
    command
        .env_remove("TASKS_WINDOWS_EXE")
        .env_remove("TASKS_PROJECT");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command
}

fn fixture() -> (TempDir, Uuid, Store) {
    let root = tempfile::tempdir().expect("temporary directory");
    let project = Uuid::new_v4();
    create_project_db(root.path(), &project).expect("database");
    let store = Store::open_rw(root.path(), &project.to_string()).expect("open");
    (root, project, store)
}

#[test]
fn selected_history_event_must_belong_to_requested_task() {
    let (_root, _project, mut store) = fixture();
    let (_, _, first_event) = store
        .create_task("first", "first body", TaskStatus::Ready, Vec::new())
        .expect("first");
    let (_, _, second_event) = store
        .create_task("second", "second body", TaskStatus::Ready, Vec::new())
        .expect("second");
    let first_event = first_event.expect("first event");
    let second_event = second_event.expect("second event");
    let selected = store
        .history(1, None, 20, Some(first_event))
        .expect("selected event")
        .1
        .expect("event");
    assert_eq!(selected.task_id, Some(1));
    assert!(store.history(1, None, 20, Some(second_event)).is_err());
    assert!(store.history(2, None, 20, Some(first_event)).is_err());
}

#[test]
fn selected_history_text_and_json_include_the_same_snapshot() {
    let (root, project, mut store) = fixture();
    let (_, _, event) = store
        .create_task(
            "complete title",
            "complete body Ω",
            TaskStatus::Ready,
            Vec::new(),
        )
        .expect("task");
    let event = event.expect("event").to_string();
    let project_text = project.to_string();
    let binary = env!("CARGO_BIN_EXE_tasks");
    let common = [
        "--data-root",
        root.path().to_str().expect("UTF-8 root"),
        "--project",
        project_text.as_str(),
        "history",
        "T-1",
        "--event",
        event.as_str(),
    ];
    let text = cli(binary)
        .args(["--format", "text"])
        .args(common)
        .output()
        .expect("text history");
    assert!(
        text.status.success(),
        "{}",
        String::from_utf8_lossy(&text.stderr)
    );
    let text = String::from_utf8(text.stdout).expect("text UTF-8");
    assert!(text.contains("complete title"));
    assert!(text.contains("complete body Ω"));

    let json = cli(binary)
        .args(["--format", "json"])
        .args(common)
        .output()
        .expect("JSON history");
    assert!(json.status.success());
    let value: Value = serde_json::from_slice(&json.stdout).expect("JSON output");
    let snapshot = &value["data"]["items"][0]["snapshot"];
    assert_eq!(snapshot["title"], "complete title");
    assert_eq!(snapshot["body"], "complete body Ω");
}

#[test]
fn compare_and_restore_selectively_preserve_history_and_reject_stale_writes() {
    use tasks_cli::model::{Priority, TaskUpdate};
    let (root, project, mut store) = fixture();
    store
        .create_task("prerequisite", "", TaskStatus::Ready, vec![])
        .unwrap();
    let (_, _, event) = store
        .create_task_with_priority_labels(
            "before",
            "original Ω\r\nbody",
            TaskStatus::Ready,
            vec![1],
            vec!["old".into()],
            Priority::P0,
        )
        .unwrap();
    let event = event.unwrap().to_string();
    let (_, _, _, changed) = store
        .update_task(
            2,
            1,
            TaskUpdate {
                title: Some("after".into()),
                body: Some("new".into()),
                status: Some(TaskStatus::Blocked),
                priority: Some(Priority::P3),
                labels: Some(vec![]),
                deps: Some(vec![]),
                ..Default::default()
            },
        )
        .unwrap();
    let changed = changed.unwrap().to_string();
    let run = |args: &[&str]| {
        cli(env!("CARGO_BIN_EXE_tasks"))
            .arg("--data-root")
            .arg(root.path())
            .args(["--project", &project.to_string(), "--format", "json"])
            .args(args)
            .output()
            .unwrap()
    };
    let ok = |args: &[&str]| {
        let out = run(args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"].clone()
    };
    let original = ok(&["history", "2", "--event", &event]);
    let compare = [
        "compare",
        "2",
        "--from-event",
        &event,
        "--to-event",
        &changed,
    ];
    let text = cli(env!("CARGO_BIN_EXE_tasks"))
        .arg("--data-root")
        .arg(root.path())
        .args(["--project", &project.to_string(), "--format", "text"])
        .args(compare)
        .output()
        .unwrap();
    assert!(text.status.success());
    assert!(String::from_utf8_lossy(&text.stdout).starts_with("Task T-002:"));
    let diff = ok(&compare);
    assert_eq!(diff["id"], 2);
    assert_eq!(diff["display_id"], "T-002");
    assert_eq!(diff["changes"].as_array().unwrap().len(), 6);
    assert_eq!(
        diff["changes"][1],
        serde_json::json!({"field":"body","before":"original Ω\r\nbody","after":"new"})
    );
    assert!(
        !run(&["restore", "2", "--event", "1", "--expect-version", "2"])
            .status
            .success()
    );
    assert!(!run(&[
        "restore",
        "2",
        "--event",
        &event,
        "--expect-version",
        "2",
        "--fields",
        "attachments"
    ])
    .status
    .success());
    let partial = [
        "restore",
        "2",
        "--event",
        &event,
        "--expect-version",
        "2",
        "--fields",
        "body,priority",
    ];
    let receipt = ok(&partial);
    assert_eq!(receipt["version"], 3);
    assert_eq!(run(&partial).status.code(), Some(4));
    let now = ok(&["show", "2"]);
    assert_eq!(now["title"], "after");
    assert_eq!(now["body"], "original Ω\r\nbody");
    assert_eq!(now["priority"], "P0");
    assert_eq!(now["status"], "blocked");
    let restored = ok(&["restore", "2", "--event", &event, "--expect-version", "3"]);
    assert_eq!(restored["version"], 4);
    let restored_event = restored["event_id"].to_string();
    assert_eq!(
        ok(&[
            "compare",
            "2",
            "--from-event",
            &event,
            "--to-event",
            &restored_event
        ])["changes"],
        serde_json::json!([])
    );
    let no_change = ok(&["restore", "2", "--event", &event, "--expect-version", "4"]);
    assert_eq!(no_change["version"], 4);
    assert!(no_change["event_id"].is_null());
    assert_eq!(ok(&["history", "2", "--event", &event]), original);
    assert_eq!(ok(&["history", "2"])["items"].as_array().unwrap().len(), 4);

    // Reversing the graph since v1 makes the original dependency unsafe.
    ok(&[
        "update",
        "2",
        "--expect-version",
        "4",
        "--clear-deps",
        "--title",
        "keep",
    ]);
    ok(&["update", "1", "--expect-version", "1", "--deps", "2"]);
    assert!(
        !run(&["restore", "2", "--event", &event, "--expect-version", "5"])
            .status
            .success()
    );
    assert_eq!(ok(&["show", "2"])["title"], "keep");
    assert_eq!(ok(&["show", "2"])["version"], 5);
}

#[test]
fn legacy_snapshots_never_silently_clear_missing_fields() {
    use tasks_cli::history::{Field, Snapshot};
    let mut item = serde_json::json!({"event_id":7,"resulting_version":2,
        "snapshot":{"id":4,"version":2,"title":"old","status":"ready"}});
    let snapshot = Snapshot::read(4, 7, "T-004".into(), &item).unwrap();
    assert!(snapshot.changes(&[]).is_err());
    let patch = snapshot.changes(&[Field::Status]).unwrap();
    assert_eq!(patch.status, Some(TaskStatus::Ready));
    assert!(patch.labels.is_none());
    assert!(Snapshot::read(5, 7, "T-005".into(), &item).is_err());
    item["snapshot"] = "legacy text".into();
    assert!(Snapshot::read(4, 7, "T-004".into(), &item).is_err());
}

#[test]
fn selected_history_reply_requires_exactly_one_item() {
    use tasks_cli::history::Snapshot;
    let item = serde_json::json!({"event_id":7,"resulting_version":2,
        "snapshot":{"id":4,"version":2,"title":"old"}});
    let mut reply = serde_json::json!({"display_id":"FIX-004","items":[item]});
    let snapshot = Snapshot::from_history_reply(4, 7, &reply).unwrap();
    assert!(snapshot
        .compare(&snapshot)
        .text()
        .starts_with("Task FIX-004:"));
    for items in [
        serde_json::json!([item, item]),
        serde_json::json!([]),
        Value::Null,
    ] {
        reply["items"] = items;
        assert!(Snapshot::from_history_reply(4, 7, &reply).is_err());
    }
}
