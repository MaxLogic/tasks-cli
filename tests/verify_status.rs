#![cfg(feature = "server")]
mod support;
use serde_json::Value as Json;
use support::cli::Cli;
#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn cli_takes_a_dependent_chain_through_to_verify_and_guards_done() {
    let cli = Cli::new();
    let a = cli.create("first", "");
    let b = cli.create("second", "T-1");
    let c = cli.create("third", "T-2");
    assert_eq!(cli.list(&[]), vec![a]);

    let va = cli.move_to(a, 1, "in-progress");
    let va = cli.move_to(a, va, "to-verify");
    // The dependent is runnable while its prerequisite awaits the batch gate.
    assert_eq!(cli.list(&[]), vec![b]);
    let vb = cli.move_to(b, 1, "in-progress");
    let vb = cli.move_to(b, vb, "to-verify");
    assert_eq!(cli.list(&[]), vec![c]);
    let vc = cli.move_to(c, 1, "in-progress");
    let vc = cli.move_to(c, vc, "to-verify");
    assert_eq!(cli.list(&[]), Vec::<u64>::new());
    assert_eq!(cli.list(&["--status", "to-verify"]), vec![a, b, c]);
    assert_eq!(cli.list(&["--open"]), vec![a, b, c]);

    // Guard: completing out of dependency order fails with exit 2, no write.
    let refused = cli.status(c, vc, "done");
    assert_eq!(refused.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("T-002 (to-verify)"), "{stderr}");
    let error = serde_json::from_slice::<Json>(&refused.stderr).unwrap()["error"].clone();
    assert_eq!(error["code"], "validation");
    assert_eq!(
        error["open_prerequisites"],
        serde_json::json!({
            "task": 3,
            "task_display_id": "T-003",
            "prerequisites": [{"id": 2, "display_id": "T-002", "status": "to-verify"}]
        })
    );
    assert!(refused.stdout.is_empty());
    let shown = cli.ok(&["show", "T-3"]);
    assert_eq!(shown["version"].as_u64(), Some(vc));
    assert_eq!(shown["status"], "to-verify");

    // Pass: done in dependency order.
    cli.move_to(a, va, "done");
    cli.move_to(b, vb, "done");
    cli.move_to(c, vc, "done");
    assert_eq!(cli.list(&["--open"]), Vec::<u64>::new());
}
