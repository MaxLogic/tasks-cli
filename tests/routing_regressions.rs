mod support;
#[cfg(feature = "server")]
use serde_json::Value;
#[cfg(feature = "server")]
use std::process::Stdio;
use tasks_cli::registry;
use uuid::Uuid;

#[test]
fn accepted_uuid_spellings_resolve_and_bind_the_canonical_project() {
    let data = tempfile::tempdir().expect("data root");
    let root = tempfile::tempdir().expect("workspace");
    let id = Uuid::parse_str("abcdef12-abcd-4def-8123-abcdef123456").expect("UUID");
    for spelling in [
        id.to_string().to_uppercase(),
        id.simple().to_string(),
        id.braced().to_string(),
    ] {
        assert_eq!(
            registry::resolve_project(data.path(), Some(&spelling), None).expect("resolve"),
            id.to_string()
        );
        assert_eq!(
            registry::bind_remote_root(data.path(), root.path(), spelling).expect("bind"),
            id.to_string()
        );
    }
    assert_eq!(
        registry::list_bindings(data.path())
            .expect("bindings")
            .bindings
            .len(),
        1
    );
}

#[cfg(feature = "server")]
#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn repeated_init_reuses_identity_and_does_not_create_orphans() {
    let data = tempfile::tempdir().expect("data root");
    let project_root = tempfile::tempdir().expect("project root");
    let host = support::hosted::Host::with_seed(data.path(), |_| {});
    let init = || {
        support::remote_fixture::ok(support::remote_fixture::run(
            data.path(),
            &[
                "init",
                "--root",
                project_root.path().to_str().unwrap(),
                "--key",
                "RE",
            ],
        ))
    };
    let first = init();
    let second = init();
    assert_eq!(first["project_id"], second["project_id"]);
    assert_eq!(
        host.schema
            .connect()
            .query_one("SELECT count(*) FROM projects", &[])
            .unwrap()
            .get::<_, i64>(0),
        1
    );
    let registry = registry::list_bindings(data.path()).expect("registry");
    assert_eq!(registry.bindings.len(), 1);
    assert_eq!(
        registry.bindings[0].project_id,
        first["project_id"].as_str().unwrap()
    );
}

#[cfg(feature = "server")]
#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn concurrent_init_processes_publish_one_binding_and_one_project() {
    let data = tempfile::tempdir().expect("data root");
    let project_root = tempfile::tempdir().expect("project root");
    let host = support::hosted::Host::with_seed(data.path(), |_| {});
    let binary = env!("CARGO_BIN_EXE_tasks");
    let data_text = data.path().to_str().expect("UTF-8 data root");
    let root_text = project_root.path().to_str().expect("UTF-8 project root");
    let args = [
        "--format=json",
        "--data-root",
        data_text,
        "init",
        "--root",
        root_text,
        "--key",
        "RR",
    ];
    let first = support::process::command(binary)
        .args(args)
        .env_remove("TASKS_WINDOWS_EXE")
        .env_remove("TASKS_PROJECT")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("first init");
    let second = support::process::command(binary)
        .args(args)
        .env_remove("TASKS_WINDOWS_EXE")
        .env_remove("TASKS_PROJECT")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("second init");
    let first = first.wait_with_output().expect("first status");
    let second = second.wait_with_output().expect("second status");
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let first: Value = serde_json::from_slice(&first.stdout).expect("first JSON");
    let second: Value = serde_json::from_slice(&second.stdout).expect("second JSON");
    assert_eq!(first["project_id"], second["project_id"]);
    assert_eq!(
        host.schema
            .connect()
            .query_one("SELECT count(*) FROM projects", &[])
            .unwrap()
            .get::<_, i64>(0),
        1
    );
    assert_eq!(
        registry::list_bindings(data.path())
            .expect("registry")
            .bindings
            .len(),
        1
    );
}

#[test]
fn stale_binding_does_not_block_a_new_valid_binding() {
    let data = tempfile::tempdir().expect("data root");
    let old_root = tempfile::tempdir().expect("old root");
    let old = Uuid::new_v4();
    registry::bind_remote_root(data.path(), old_root.path(), old.to_string()).unwrap();
    let old_path = old_root.path().to_path_buf();
    drop(old_root);
    assert!(!old_path.exists());

    let replacement = tempfile::tempdir().expect("replacement root");
    let replacement_id = Uuid::new_v4();
    registry::bind_remote_root(data.path(), replacement.path(), replacement_id.to_string())
        .expect("replacement bind");
    let resolved = registry::resolve_project(data.path(), None, Some(replacement.path()))
        .expect("replacement route");
    assert_eq!(resolved, replacement_id.to_string());
    assert_ne!(resolved, old.to_string());
}
