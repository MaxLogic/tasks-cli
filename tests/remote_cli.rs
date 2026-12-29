#![cfg(feature = "server")]
mod support;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use support::remote_fixture::{command, ok, run, Fixture};
use tasks_cli::remote::pending::PendingStore;

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn malformed_receipt_never_echoes_private_payload_in_errors_or_diagnostics() {
    use support::https::{Reply, TlsFixture};
    use tasks_cli::remote::{client::RemoteClient, config::Profile, pending::PendingWrite};

    const SENTINEL: &str = "PRIVATE_PAYLOAD_SENTINEL";
    let f = Fixture::new();
    let mut profile = tasks_cli::remote::config::load(&f.clients[0]).unwrap();
    let Profile::Remote {
        server_url,
        server_id,
        credential_id,
        private_ca,
        ..
    } = &mut profile;
    let request = PendingWrite::new(
        *server_id,
        *credential_id,
        "POST",
        "/v1/projects",
        json!({}),
    )
    .unwrap();
    let gateway = TlsFixture::new(
        "localhost",
        false,
        Reply::JsonRoutes(vec![(
            "/v1/projects".into(),
            json!({"receipt":{
                "request_id":request.request_id,
                "route":"POST /v1/projects",
                "payload_sha256":request.payload_sha256().unwrap(),
                "status":SENTINEL
            }}),
        )]),
    );
    *server_url = gateway.url();
    *private_ca = gateway.options().private_ca;
    tasks_cli::remote::config::save(&f.clients[0], &profile).unwrap();
    PendingStore::new(&f.clients[0])
        .unwrap()
        .save(&request)
        .unwrap();
    let client = RemoteClient::new(&profile).unwrap();
    let error = client
        .reconcile(&f.clients[0], request.request_id)
        .unwrap_err();
    assert!(
        !format!("{error}\n{error:?}").contains(SENTINEL),
        "private receipt value leaked through an error representation"
    );
    let output = run(
        &f.clients[0],
        &["remote", "reconcile", &request.request_id.to_string()],
    );
    assert_eq!(output.status.code(), Some(5));
    for stream in [&output.stdout, &output.stderr] {
        assert!(
            !String::from_utf8_lossy(stream).contains(SENTINEL),
            "private receipt value leaked through CLI output"
        );
    }
    let error: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(error["error"]["code"], "unknown_write_outcome");
    #[cfg(feature = "test-hooks")]
    assert!(error["error"]["message"]
        .as_str()
        .unwrap()
        .contains("[stage=receipt_json: malformed_receipt_json]"));
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn intermediary_json_error_after_commit_keeps_the_original_recovery_request() {
    let f = Fixture::new();
    let project = f.project();
    let id = project.to_string();
    let body = f.body("exact");
    f.substitute_write.store(true, Ordering::SeqCst);
    let response = run(
        &f.clients[0],
        &[
            "--project",
            &id,
            "create",
            "--title",
            "once",
            "--body-file",
            body.to_str().unwrap(),
        ],
    );
    assert_eq!(response.status.code(), Some(5));
    let error: Value = serde_json::from_slice(&response.stderr).unwrap();
    assert_eq!(error["error"]["code"], "unknown_write_outcome");
    let receipt = error["error"]["request_id"].as_str().unwrap();
    let original_message = format!("remote service: write outcome is unknown; run tasks remote reconcile {receipt} with this profile before another mutation");
    #[cfg(not(feature = "test-hooks"))]
    assert_eq!(error["error"]["message"], original_message);
    #[cfg(feature = "test-hooks")]
    assert_eq!(
        error["error"]["message"],
        format!("{original_message} [stage=receipt_missing: missing_receipt]")
    );
    assert_eq!(
        PendingStore::new(&f.clients[0])
            .unwrap()
            .list()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ok(run(&f.clients[0], &["remote", "reconcile", receipt]))["data"]["id"],
        1
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn two_clients_share_state_versions_errors_and_registered_attribution() {
    let f = Fixture::new();
    let project = f.project();
    let id = project.to_string();
    let workspace = f.root.path().join("workspace");
    let repeated = ok(run(
        &f.clients[0],
        &[
            "init",
            "--root",
            workspace.to_str().unwrap(),
            "--key",
            "FIX",
        ],
    ));
    assert_eq!(repeated["project_id"], id);
    // Registry routing remains authoritative after an identity file is lost.
    std::fs::remove_file(workspace.join(".tasks.json")).unwrap();
    let registry_only = ok(run(
        &f.clients[0],
        &[
            "init",
            "--root",
            workspace.to_str().unwrap(),
            "--key",
            "FIX",
        ],
    ));
    assert_eq!(registry_only["project_id"], id);
    let body = f.body("complete ĂŽÂ©\r\nbody");
    let created = ok(run(
        &f.clients[0],
        &[
            "--project",
            &id,
            "create",
            "--title",
            "first",
            "--body-file",
            body.to_str().unwrap(),
            "--status",
            "todo",
        ],
    ));
    assert_eq!(created["data"]["display_id"], "FIX-001");
    let shown = ok(run(&f.clients[1], &["--project", &id, "show", "FIX-001"]));
    assert_eq!(shown["data"]["body"], "complete ĂŽÂ©\r\nbody");
    let routed = ok(
        command(&f.clients[1], &["--project", &id, "show", "FIX-001"])
            .env("TASKS_WINDOWS_EXE", "deliberately-missing-backend.exe")
            .output()
            .unwrap(),
    );
    assert_eq!(routed["data"]["id"], 1);
    let local = f.root.path().join("unconfigured-local");
    std::fs::create_dir(&local).unwrap();
    let before = f.gateway.requests();
    assert_eq!(
        run(&local, &["--project", &id, "show", "FIX-001"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(f.gateway.requests(), before);
    ok(run(
        &f.clients[1],
        &[
            "--project",
            &id,
            "update",
            "FIX-001",
            "--expect-version",
            "1",
            "--title",
            "changed",
        ],
    ));
    let stale = run(
        &f.clients[0],
        &[
            "--project",
            &id,
            "update",
            "FIX-001",
            "--expect-version",
            "1",
            "--title",
            "stale",
        ],
    );
    assert_eq!(stale.status.code(), Some(4));
    assert_eq!(
        serde_json::from_slice::<Value>(&stale.stderr).unwrap()["error"]["conflict"],
        json!({"expected":1,"current":2})
    );
    let history = ok(run(
        &f.clients[0],
        &["--project", &id, "history", "FIX-001", "--event", "2"],
    ));
    assert_eq!(
        history["data"]["items"][0]["attribution"]["actor_authority"],
        "credential"
    );
    let diff = ok(run(
        &f.clients[0],
        &[
            "--project",
            &id,
            "compare",
            "FIX-001",
            "--from-event",
            "1",
            "--to-event",
            "2",
        ],
    ));
    assert_eq!(diff["data"]["id"], 1);
    assert_eq!(diff["data"]["display_id"], "FIX-001");
    assert_eq!(
        diff["data"]["changes"],
        json!([{"field":"title","before":"first","after":"changed"}])
    );
    let restore = [
        "--project",
        &id,
        "restore",
        "FIX-001",
        "--event",
        "1",
        "--expect-version",
        "2",
    ];
    let result = ok(run(&f.clients[0], &restore));
    assert_eq!(result["data"]["version"], 3);
    assert_eq!(run(&f.clients[1], &restore).status.code(), Some(4));
    let restored = ok(run(
        &f.clients[1],
        &["--project", &id, "history", "FIX-001", "--event", "3"],
    ));
    assert_eq!(restored["data"]["items"][0]["snapshot"]["title"], "first");
    assert_eq!(
        restored["data"]["items"][0]["attribution"]["actor_authority"],
        "credential"
    );
    assert!(PendingStore::new(&f.clients[0])
        .unwrap()
        .list()
        .unwrap()
        .is_empty());
    assert!(PendingStore::new(&f.clients[1])
        .unwrap()
        .list()
        .unwrap()
        .is_empty());
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn committed_response_loss_retains_one_request_and_reconciliation_never_rebases() {
    let f = Fixture::new();
    let project = f.project();
    let id = project.to_string();
    let body = f.body("exact");
    f.drop_write.store(true, Ordering::SeqCst);
    let unknown = run(
        &f.clients[0],
        &[
            "--project",
            &id,
            "create",
            "--title",
            "once",
            "--body-file",
            body.to_str().unwrap(),
        ],
    );
    assert_eq!(unknown.status.code(), Some(5));
    let error: Value = serde_json::from_slice(&unknown.stderr).unwrap();
    assert_eq!(error["error"]["code"], "unknown_write_outcome");
    let receipt = error["error"]["request_id"].as_str().unwrap();
    let blocked = run(
        &f.clients[0],
        &[
            "--project",
            &id,
            "create",
            "--title",
            "second",
            "--body-file",
            body.to_str().unwrap(),
        ],
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&blocked.stderr).unwrap()["error"]["code"],
        "pending_write"
    );
    let recovered = ok(run(&f.clients[0], &["remote", "reconcile", receipt]));
    assert_eq!(recovered["data"]["id"], 1);
    let mut database = f.schema.connect();
    for query in [
        "SELECT count(*) FROM tasks WHERE project_id=$1",
        "SELECT count(*) FROM events WHERE entity_type='task' AND project_id=$1",
    ] {
        assert_eq!(
            database.query_one(query, &[&id]).unwrap().get::<_, i64>(0),
            1
        );
    }
    assert!(PendingStore::new(&f.clients[0])
        .unwrap()
        .list()
        .unwrap()
        .is_empty());
    drop(database);
    f.drop_write.store(true, Ordering::SeqCst);
    let lost = run(
        &f.clients[0],
        &[
            "--project",
            &id,
            "update",
            "FIX-001",
            "--expect-version",
            "1",
            "--title",
            "original update",
        ],
    );
    let lost: Value = serde_json::from_slice(&lost.stderr).unwrap();
    let request = lost["error"]["request_id"].as_str().unwrap();
    ok(run(
        &f.clients[1],
        &[
            "--project",
            &id,
            "update",
            "FIX-001",
            "--expect-version",
            "2",
            "--title",
            "later external update",
        ],
    ));
    let replay = ok(run(&f.clients[0], &["remote", "reconcile", request]));
    assert_eq!(replay["data"]["version"], 2);
    let current = ok(run(&f.clients[0], &["--project", &id, "show", "FIX-001"]));
    assert_eq!(current["data"]["version"], 3);
    assert_eq!(current["data"]["title"], "later external update");
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn outage_and_retired_maintenance_never_touch_leftover_files() {
    let f = Fixture::new();
    let project = f.project();
    let id = project.to_string();
    let poison = f.clients[0].join("projects").join(&id);
    std::fs::create_dir_all(&poison).unwrap();
    let path = poison.join("TASKS.sqlite");
    std::fs::write(&path, b"poisoned leftover").unwrap();
    let unsupported = run(
        &f.clients[0],
        &[
            "--project",
            &id,
            "import",
            "--file",
            "missing-do-not-open.md",
        ],
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&unsupported.stderr).unwrap()["error"]["code"],
        "usage"
    );
    let mut profile = tasks_cli::remote::config::load(&f.clients[0]).unwrap();
    let tasks_cli::remote::config::Profile::Remote { server_url, .. } = &mut profile;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    *server_url = format!("https://localhost:{port}");
    tasks_cli::remote::config::save(&f.clients[0], &profile).unwrap();
    let unavailable = run(&f.clients[0], &["--project", &id, "show", "FIX-001"]);
    assert_eq!(unavailable.status.code(), Some(5));
    assert_eq!(
        serde_json::from_slice::<Value>(&unavailable.stderr).unwrap()["error"]["code"],
        "service_unavailable"
    );
    assert_eq!(std::fs::read(path).unwrap(), b"poisoned leftover");
    assert_eq!(std::fs::read_dir(poison).unwrap().count(), 1);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn complete_export_publishes_once_and_interrupted_export_publishes_nothing() {
    let f = Fixture::new();
    let project = f.project();
    let id = project.to_string();
    let body = f.body(&"x".repeat(64 * 1024));
    ok(run(
        &f.clients[0],
        &[
            "--project",
            &id,
            "create",
            "--title",
            "export",
            "--body-file",
            body.to_str().unwrap(),
        ],
    ));
    let out = f.root.path().join("complete.md");
    ok(run(
        &f.clients[0],
        &["--project", &id, "export", "--out", out.to_str().unwrap()],
    ));
    let expected = std::fs::read(&out).unwrap();
    assert!(expected.len() > 64 * 1024);
    assert_eq!(
        run(
            &f.clients[0],
            &["--project", &id, "export", "--out", out.to_str().unwrap()]
        )
        .status
        .code(),
        Some(2)
    );
    assert_eq!(std::fs::read(&out).unwrap(), expected);
    let interrupted = f.root.path().join("interrupted.md");
    f.truncate_export.store(true, Ordering::SeqCst);
    assert_eq!(
        run(
            &f.clients[0],
            &[
                "--project",
                &id,
                "export",
                "--out",
                interrupted.to_str().unwrap()
            ]
        )
        .status
        .code(),
        Some(5)
    );
    assert!(!interrupted.exists());
    assert!(!std::fs::read_dir(f.root.path()).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".tasks-export-")));
}

#[cfg(unix)]
#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn export_refuses_a_directory_where_another_user_can_replace_entries() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let id = f.project().to_string();
    let directory = f.root.path().join("shared-export");
    std::fs::create_dir(&directory).unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o777)).unwrap();
    let out = directory.join("result.md");
    assert!(!run(
        &f.clients[0],
        &["--project", &id, "export", "--out", out.to_str().unwrap()]
    )
    .status
    .success());
    assert!(!out.exists());
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn enrichment_uses_batched_remote_titles_and_preserves_local_text_rules() {
    let f = Fixture::new();
    let project = f.project();
    let id = project.to_string();
    let body = f.body("private body");
    ok(run(
        &f.clients[0],
        &[
            "--project",
            &id,
            "create",
            "--title",
            "Title ĂŽÂ©",
            "--body-file",
            body.to_str().unwrap(),
        ],
    ));
    let foreign_workspace = f.root.path().join("foreign");
    std::fs::create_dir(&foreign_workspace).unwrap();
    let foreign = ok(run(
        &f.clients[0],
        &[
            "init",
            "--root",
            foreign_workspace.to_str().unwrap(),
            "--key",
            "OTH",
        ],
    ));
    ok(run(
        &f.clients[0],
        &[
            "--project",
            foreign["project_id"].as_str().unwrap(),
            "create",
            "--title",
            "Foreign",
            "--body-file",
            body.to_str().unwrap(),
        ],
    ));
    let input = f.root.path().join("text.txt");
    std::fs::write(
        &input,
        "FIX-001 T-1 FIX-999 OTH-001 OTH-999 UTF-8 https://example.test/FIX-001\r\n",
    )
    .unwrap();
    let before = f.gateway.requests();
    let result = ok(run(
        &f.clients[1],
        &[
            "--project",
            &id,
            "enrich",
            "--file",
            input.to_str().unwrap(),
        ],
    ));
    assert_eq!(
        result["data"]["text"],
        "FIX-001 (Title ĂŽÂ©) T-1 (Title ĂŽÂ©) FIX-999 OTH-001 (Foreign) OTH-999 UTF-8 https://example.test/FIX-001\r\n"
    );
    assert_eq!(
        result["data"]["unknown_refs"],
        json!(["FIX-999", "OTH-999"])
    );
    assert!(f.gateway.requests() - before <= 2);
}

/// Sentry TASKS-CLI-1: a remote `show` whose stdout reader already closed
/// the pipe must end quietly instead of panicking in `print!`.
#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn remote_show_ends_quietly_when_the_reader_closed_stdout() {
    let f = Fixture::new();
    let id = f.project().to_string();
    let body = f.body("body");
    let created = [
        "--project",
        &id,
        "create",
        "--title",
        "piped",
        "--body-file",
        body.to_str().unwrap(),
    ];
    ok(run(&f.clients[0], &created));
    for args in [&["--project", &id, "show", "1"][..], &created[..]] {
        for format in ["json", "text"] {
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            let output = command(&f.clients[0], args)
                .args(["--format", format])
                .stdout(writer)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(0), "{args:?} {format}: {stderr}");
            assert!(stderr.is_empty(), "{args:?} {format}: {stderr}");
        }
    }
    let listed = ok(run(&f.clients[1], &["--project", &id, "list", "--open"]));
    assert_eq!(listed["data"]["items"].as_array().map(Vec::len), Some(3));
}
