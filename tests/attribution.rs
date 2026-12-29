#![cfg(feature = "server")]
mod support;
use serde_json::Value;
use support::cli::Cli;
use uuid::Uuid;

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn signed_task_and_rules_history_preserve_request_and_actor_context() {
    let c = Cli::new();
    c.create("audit", "");
    c.ok(&["update", "1", "--expect-version", "1", "--title", "renamed"]);
    let body = c.root.path().join("body.md");
    for version in ["1", "2"] {
        c.ok(&[
            "rules",
            "set",
            "--body-file",
            body.to_str().unwrap(),
            "--expect-version",
            version,
        ]);
    }
    let mut db = c.host.schema.connect();
    let rows = db
        .query("SELECT attribution_json FROM events ORDER BY event_id", &[])
        .unwrap();
    assert_eq!(rows.len(), 3, "unchanged rules must not produce an event");
    for row in rows {
        let v: Value = serde_json::from_str(row.get(0)).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert!(Uuid::parse_str(v["request_id"].as_str().unwrap()).is_ok());
        assert_eq!(v["actor_id"], "viewer-test");
        assert_eq!(
            db.query_one(
                "SELECT count(*) FROM mutation_receipts WHERE request_id=$1",
                &[&v["request_id"].as_str().unwrap()]
            )
            .unwrap()
            .get::<_, i64>(0),
            1
        );
    }
    let history = c.ok(&["history", "1"]);
    assert_eq!(
        history["items"][0]["attribution"]["actor_id"],
        "viewer-test"
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn failed_history_insert_rolls_back_task_and_receipt() {
    let c = Cli::new();
    c.create("audit", "");
    let mut db = c.host.schema.connect();
    db.batch_execute(
        "CREATE FUNCTION fail_audit() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN RAISE EXCEPTION 'injected audit failure'; END $$;
        CREATE TRIGGER injected BEFORE INSERT ON events FOR EACH ROW EXECUTE FUNCTION fail_audit()",
    )
    .unwrap();
    let result = c.run(&[
        "update",
        "1",
        "--title",
        "must not persist",
        "--expect-version",
        "1",
    ]);
    assert!(!result.status.success());
    let row=db.query_one("SELECT title,version,(SELECT count(*) FROM events),(SELECT count(*) FROM mutation_receipts) FROM tasks WHERE id=1",&[]).unwrap();
    assert_eq!(row.get::<_, &str>(0), "audit");
    for column in 1..=3 {
        assert_eq!(row.get::<_, i64>(column), 1);
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn metadata_is_immutable_and_failed_audit_cannot_publish_new_key() {
    let c = Cli::new();
    for _ in 0..2 {
        c.ok(&["project-key", "--set", "AUD"]);
    }
    let mut db = c.host.schema.connect();
    let row = db
        .query_one(
            "SELECT operation,attribution_json FROM metadata_events",
            &[],
        )
        .unwrap();
    assert_eq!(row.get::<_, &str>(0), "set-key");
    let v: Value = serde_json::from_str(row.get(1)).unwrap();
    assert_eq!(v["actor_id"], "viewer-test");
    assert!(db.execute("DELETE FROM metadata_events", &[]).is_err());
    db.batch_execute("CREATE FUNCTION fail_audit() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN RAISE EXCEPTION 'injected audit failure'; END $$;
        CREATE TRIGGER injected BEFORE INSERT ON metadata_events FOR EACH ROW EXECUTE FUNCTION fail_audit()").unwrap();
    let result = c.run(&["project-key", "--set", "BUG"]);
    assert!(!result.status.success());
    assert_eq!(c.ok(&["project-key"])["project_key"], "AUD");
    assert_eq!(
        db.query_one("SELECT count(*) FROM events", &[])
            .unwrap()
            .get::<_, i64>(0),
        0
    );
    assert_eq!(
        db.query_one("SELECT count(*) FROM mutation_receipts", &[])
            .unwrap()
            .get::<_, i64>(0),
        2
    );
}
