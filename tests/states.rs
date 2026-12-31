#![cfg(feature = "server")]
mod support;
use std::fs;
use uuid::Uuid;
#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn canonical_states_work_in_cli_output_filters_and_exports() {
    let root = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let _host = support::hosted::Host::new(root.path(), id);
    let body = root.path().join("body.md");
    fs::write(&body, "body").unwrap();
    for (index, state) in [
        "draft",
        "todo",
        "in-progress",
        "blocked",
        "to-verify",
        "done",
        "cancelled",
    ]
    .iter()
    .enumerate()
    {
        let mut command = support::process::command(env!("CARGO_BIN_EXE_tasks"));
        command.args([
            "--data-root",
            root.path().to_str().unwrap(),
            "--project",
            &id.to_string(),
            "--format",
            "json",
            "create",
            "--title",
            state,
            "--body-file",
            body.to_str().unwrap(),
        ]);
        if index != 0 {
            command.args(["--status", state]);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["data"]["status"], *state);
    }
    let export = root.path().join("export.md");
    let output = support::process::command(env!("CARGO_BIN_EXE_tasks"))
        .arg("--data-root")
        .arg(root.path())
        .arg("--project")
        .arg(id.to_string())
        .args(["export", "--out"])
        .arg(&export)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = fs::read_to_string(&export).unwrap();
    assert!(text.contains("## draft\n"));
    assert!(text.contains("## todo\n"));
    assert!(!text.contains("Status: backlog"));
    for state in ["to-verify", "blocked", "done", "cancelled", "in-progress"] {
        assert!(text.contains(&format!("## {state}\n")), "{text}");
    }
    let output = support::process::command(env!("CARGO_BIN_EXE_tasks"))
        .args([
            "--data-root",
            root.path().to_str().unwrap(),
            "--project",
            &id.to_string(),
            "--format",
            "json",
            "list",
            "--status",
            "todo",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["data"]["items"][0]["status"], "todo");
}
