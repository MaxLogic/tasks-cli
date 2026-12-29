mod support;
use serde_json::Value;

fn parse_error(output: std::process::Output) -> Value {
    assert!(!output.status.success());
    serde_json::from_slice(&output.stderr).expect("structured JSON error")
}

#[test]
fn clap_usage_errors_use_the_json_error_envelope() {
    let temp = tempfile::tempdir().unwrap();
    let output = support::process::command(env!("CARGO_BIN_EXE_tasks"))
        .arg("--data-root")
        .arg(temp.path())
        .args(["--format=json", "not-a-command"])
        .output()
        .expect("CLI");
    assert_eq!(output.status.code(), Some(2));
    let value = parse_error(output);
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["error"]["code"], "usage");
    assert!(value["error"]["message"].as_str().is_some());
}
