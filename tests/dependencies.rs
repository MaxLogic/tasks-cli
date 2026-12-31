#![cfg(feature = "server")]
mod support;
use support::cli::Cli;

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn replacing_in_a_different_order_and_repeated_clear_have_no_event() {
    let c = Cli::new();
    c.create("one", "");
    c.create("two", "");
    c.create("owner", "2,1");
    let change = |version: &str, extra: &[&str]| {
        let mut args = vec!["update", "3", "--expect-version", version];
        args.extend_from_slice(extra);
        c.ok(&args)
    };
    let noop = change("1", &["--deps", "1,2"]);
    assert_eq!(noop["version"], 1);
    assert!(noop["event_id"].is_null());
    let clear = change("1", &["--clear-deps"]);
    assert_eq!(clear["version"], 2);
    assert!(clear["event_id"].as_u64().unwrap() > 0);
    let unchanged = change("2", &["--clear-deps"]);
    assert_eq!(unchanged["version"], 2);
    assert!(unchanged["event_id"].is_null());
    assert_eq!(
        c.host
            .schema
            .connect()
            .query_one("SELECT count(*) FROM events WHERE task_id=3", &[])
            .unwrap()
            .get::<_, i64>(0),
        2
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn create_and_replace_accept_1000_dependencies_and_refuse_1001_atomically() {
    let c = Cli::new();
    let mut db = c.host.schema.connect();
    db.batch_execute("INSERT INTO tasks SELECT project_id,n,'dep','', 'todo',1,1,1,'P2' FROM project CROSS JOIN generate_series(1,1001) n;
        UPDATE project SET next_task_number=1002").unwrap();
    let deps = |start: u64, end: u64| {
        (start..=end)
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",")
    };
    let over = deps(1, 1001);
    let body = c.root.path().join("body.md");
    let refused = c.run(&[
        "create",
        "--title",
        "refused",
        "--body-file",
        body.to_str().unwrap(),
        "--deps",
        &over,
    ]);
    assert_eq!(
        refused.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(String::from_utf8_lossy(&refused.stderr).contains("1000"));
    assert_eq!(c.create("owner", &deps(1, 1000)), 1002);
    let changed = c.ok(&[
        "update",
        "1002",
        "--expect-version",
        "1",
        "--deps",
        &deps(2, 1001),
    ]);
    assert_eq!(changed["version"], 2);
    let refused = c.run(&["update", "1002", "--expect-version", "2", "--deps", &over]);
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("1000"));
    let row=db.query_one("SELECT count(*),min(depends_on_id),max(depends_on_id) FROM dependencies WHERE task_id=1002",&[]).unwrap();
    assert_eq!(
        (
            row.get::<_, i64>(0),
            row.get::<_, i64>(1),
            row.get::<_, i64>(2)
        ),
        (1000, 2, 1001)
    );
    assert_eq!(
        db.query_one("SELECT count(*) FROM events", &[])
            .unwrap()
            .get::<_, i64>(0),
        2
    );
}
