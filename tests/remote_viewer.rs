#![cfg(feature = "server")]
mod support;
use serde_json::{json, Value};
use std::{io::Write, path::Path, process::Stdio, sync::atomic::Ordering};
use support::remote_fixture::{command, ok, run, Fixture};
use uuid::Uuid;
fn request(root: &Path, args: &[&str], body: Value) -> std::process::Output {
    let mut child = command(root, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("CODEX_THREAD_ID", "must-not-be-viewer-attribution")
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(&body).unwrap())
        .unwrap();
    child.wait_with_output().unwrap()
}
fn create(f: &Fixture, project: &str, title: &str, deps: Option<&str>) -> Value {
    let body = f.body("complete body Ω");
    let mut args = vec![
        "--project",
        project,
        "create",
        "--title",
        title,
        "--body-file",
        body.to_str().unwrap(),
        "--status",
        "todo",
    ];
    if let Some(deps) = deps {
        args.extend(["--deps", deps]);
    }
    ok(run(&f.clients[0], &args))
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn selection_lookup_returns_one_filtered_page_and_rejects_stale_task_snapshots() {
    let f = Fixture::new();
    let id = f.project().to_string();
    create(&f, &id, "tie", None);
    let mut db = f.schema.connect();
    db.execute(
        "INSERT INTO tasks(project_id,id,title,body,status,version,created_ms,updated_ms,priority)
         SELECT $1,n,'tie','body','todo',1,1,1,'P2' FROM generate_series(2,1600) n",
        &[&id],
    )
    .unwrap();
    db.execute("INSERT INTO task_labels VALUES ($1,1599,'pick')", &[&id])
        .unwrap();
    db.execute("INSERT INTO dependencies VALUES ($1,1599,1)", &[&id])
        .unwrap();
    let args = ["--project", &id, "viewer", "tasks", "--request-file", "-"];
    let page = |query| {
        let before = f.gateway.requests();
        let reply = ok(request(&f.clients[1], &args, query));
        assert_eq!(f.gateway.requests(), before + 1);
        reply["data"].clone()
    };
    let first = page(json!({"sort":"title","locate_id":1599}));
    assert_eq!(first["total_count"], 1600);
    assert_eq!(first["location"], json!({"id":1599,"index":1598}));
    assert_eq!(first["offset"], 1500);
    assert_eq!(first["items"].as_array().unwrap().len(), 100);
    assert_eq!(first["items"][98]["id"], 1599);
    assert_eq!(first["items"][98]["labels"], json!(["pick"]));
    assert_eq!(first["items"][98]["waiting_dependency_count"], 1);
    assert_eq!(first["has_more"], false);
    assert!(first["next_offset"].is_null());
    let token = &first["snapshot"];
    let ordinary = page(json!({"sort":"title","snapshot":token,"offset":1500}));
    assert!(ordinary.get("location").is_none());
    assert_eq!(ordinary["items"], first["items"]);
    assert_eq!(ordinary["snapshot"], *token);
    let moved = page(json!({"sort":"title","snapshot":token,"locate_id":2,"limit":8}));
    assert_eq!(moved["location"]["index"], 1);
    assert_eq!(moved["next_offset"], 8);
    let filtered =
        page(json!({"locate_id":1599,"query":"BODY","labels":["pick"],"readiness":"waiting"}));
    assert_eq!(filtered["location"], json!({"id":1599,"index":0}));
    assert_eq!(filtered["total_count"], 1);
    let absent = page(json!({"locate_id":1,"query":"body","readiness":"waiting","offset":800}));
    assert_eq!(absent["location"], json!({"id":1,"index":null}));
    assert_eq!(absent["offset"], 0);
    assert_eq!(absent["items"][0]["id"], 1599);
    let empty = page(json!({"query":"no such body","locate_id":1599,"offset":900}));
    assert_eq!(empty["location"], json!({"id":1599,"index":null}));
    assert_eq!(empty["items"], json!([]));
    assert_eq!(empty["offset"], 0);
    for sort in ["id", "priority", "status", "title", "created", "updated"] {
        let ranked = page(json!({"sort":sort,"direction":"desc","limit":37,"locate_id":702}));
        let compare =
            page(json!({"sort":sort,"direction":"desc","limit":37,"offset":ranked["offset"]}));
        assert_eq!(ranked["items"], compare["items"], "{sort}");
        let index = ranked["location"]["index"].as_u64().unwrap();
        assert_eq!(index / 37 * 37, ranked["offset"]);
        assert_eq!(compare["items"][index as usize % 37]["id"], 702, "{sort}");
    }
    for invalid in [
        json!(0),
        json!(-1),
        json!(null),
        json!("1"),
        json!(u64::MAX),
    ] {
        let out = request(&f.clients[1], &args, json!({"locate_id":invalid}));
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("locate_id"));
    }
    ok(run(
        &f.clients[0],
        &[
            "--project",
            &id,
            "update",
            "1",
            "--expect-version",
            "1",
            "--title",
            "changed",
        ],
    ));
    let out = request(
        &f.clients[1],
        &args,
        json!({"sort":"title","snapshot":token,"locate_id":1599}),
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stderr).unwrap()["error"]["code"],
        "stale_snapshot"
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn selection_lookup_preserves_bound_roots_and_proves_filtered_project_absence() {
    let f = Fixture::new();
    let id = f.project().to_string();
    let root = &f.clients[0];
    let mut db = f.schema.connect();
    for _ in 0..3 {
        support::hosted::insert_project(&mut db, Uuid::new_v4(), None, "A tie");
    }
    let args = ["viewer", "projects", "--request-file", "-"];
    let info = ok(run(root, &["viewer", "info"]));
    assert_eq!(info["data"]["selection_lookup"], true);
    let page = |query| ok(request(root, &args, query))["data"].clone();
    let first = page(json!({"limit":2,"locate_id":id}));
    assert_eq!(first["offset"], 2);
    assert_eq!(first["location"], json!({"id":id,"index":3}));
    assert_eq!(first["items"][1]["project_id"], id);
    let path = &first["items"][1]["roots"][0];
    assert!(path.as_str().unwrap().contains("workspace"));
    let bound = page(json!({"query":path,"locate_id":id}));
    assert_eq!(bound["location"], json!({"id":id,"index":0}));
    let token = &first["snapshot"];
    let legacy = page(json!({"limit":2,"snapshot":token}));
    assert!(legacy.get("location").is_none());
    assert_eq!(legacy["snapshot"], *token);
    let tie = &legacy["items"][1]["project_id"];
    let ranked = page(json!({"limit":1,"locate_id":tie,"snapshot":token}));
    assert_eq!(ranked["location"], json!({"id":tie,"index":1}));
    assert_eq!(ranked["next_offset"], 2);
    let absent = page(json!({"query":"A tie","limit":2,"offset":100,"locate_id":id}));
    assert_eq!(absent["location"], json!({"id":id,"index":null}));
    assert_eq!(absent["offset"], 2);
    assert_eq!(absent["items"].as_array().unwrap().len(), 1);
    for invalid in [json!(null), json!(42), json!("not a uuid")] {
        let out = request(root, &args, json!({"locate_id":invalid}));
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("locate_id"));
    }
    support::hosted::insert_project(&mut db, Uuid::new_v4(), None, "A change");
    let out = request(root, &args, json!({"snapshot":token,"locate_id":id}));
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stderr).unwrap()["error"]["code"],
        "stale_snapshot"
    );
}

#[cfg(feature = "test-hooks")]
fn assert_attachment_operations(value: &Value, expected: bool) {
    let operations = value["operations"].as_array().unwrap();
    for operation in [
        "attachment-add",
        "attachment-get",
        "attachment-detach",
        "attachment-clipboard",
    ] {
        assert_eq!(
            operations.iter().any(|v| v == operation),
            expected,
            "{operation}: {value}"
        );
    }
    assert!(
        operations.iter().any(|v| v == "show"),
        "unrelated operations must remain"
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn configure_checks_supported_range_instead_of_latest_advertised_version() {
    use tasks_cli::remote::config::{self, Profile};
    let f = Fixture::new();
    let profile = config::load(&f.clients[0]).unwrap();
    let info = tasks_cli::remote::client::RemoteClient::new(&profile)
        .unwrap()
        .info()
        .unwrap();
    assert_eq!(info["min_protocol_version"], 2);
    assert_eq!(info["max_protocol_version"], 2);
    let Profile::Remote {
        server_id,
        credential_id,
        credential_file,
        ..
    } = config::load(&f.clients[0]).unwrap();
    for (version, range, expected) in [
        (3, Some((2, 3)), None),
        (3, Some((3, 3)), Some("client_upgrade_required")),
        (1, Some((1, 1)), Some("server_upgrade_required")),
        (2, None, None),
        (3, None, Some("client_upgrade_required")),
        (3, Some((3, 2)), Some("remote_protocol")),
    ] {
        let mut info = json!({"protocol_version":version,"server_id":server_id,"ready":true});
        if let Some((min, max)) = range {
            info["min_protocol_version"] = json!(min);
            info["max_protocol_version"] = json!(max);
        }
        let gateway = support::https::TlsFixture::new(
            "localhost",
            false,
            support::https::Reply::JsonRoutes(vec![("/v1/info".into(), info)]),
        );
        let output = run(
            &f.clients[0],
            &[
                "remote",
                "configure",
                "--server-url",
                &gateway.url(),
                "--server-id",
                &server_id.to_string(),
                "--credential-id",
                &credential_id.to_string(),
                "--credential-file",
                credential_file.to_str().unwrap(),
                "--private-ca",
                gateway.options().private_ca.unwrap().to_str().unwrap(),
            ],
        );
        if let Some(code) = expected {
            assert_eq!(output.status.code(), Some(5));
            let error: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(error["error"]["code"], code, "{error}");
        } else {
            ok(output);
        }
        assert_eq!(gateway.requests(), 1);
    }
}

#[cfg(feature = "test-hooks")]
#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn server_and_remote_viewer_attachment_advertisements_agree_with_capability_hook() {
    const CASE: &str = "TASKS_TEST_VIEWER_CAPABILITY_CASE";
    let case = std::env::var(CASE).ok();
    let Some(case) = case else {
        // Isolate the server's environment from every parallel test, while
        // exercising the real hook and real CLI over the TLS fixture.
        for enabled in [true, false] {
            let mut child = support::process::command(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "--ignored",
                    "server_and_remote_viewer_attachment_advertisements_agree_with_capability_hook",
                    "--nocapture",
                ])
                .env(CASE, if enabled { "enabled" } else { "disabled" })
                .env_remove("TASKS_TEST_NO_ATTACHMENTS_CAPABILITY");
            if !enabled {
                child.env("TASKS_TEST_NO_ATTACHMENTS_CAPABILITY", "1");
            }
            let output = child.output().unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "case={enabled}\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return;
    };
    let enabled = case == "enabled";
    let f = Fixture::new();
    let profile = tasks_cli::remote::config::load(&f.clients[0]).unwrap();
    let client = tasks_cli::remote::client::RemoteClient::new(&profile).unwrap();
    let info = client.info().unwrap();
    assert_eq!(
        info["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "attachments-v1"),
        enabled
    );
    let viewer = client
        .read(http::Method::GET, "/v1/viewer/info", b"")
        .unwrap();
    assert_attachment_operations(&viewer["output"]["data"], enabled);
    // The client must use server authority, even with no hook in its own env.
    let output = command(&f.clients[0], &["viewer", "info"])
        .env_remove("TASKS_TEST_NO_ATTACHMENTS_CAPABILITY")
        .output()
        .unwrap();
    assert_attachment_operations(&ok(output)["data"], enabled);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn remote_viewer_catalog_paging_selection_history_and_attribution_keep_json_contracts() {
    let f = Fixture::new();
    let id = f.project().to_string();
    let info = ok(run(&f.clients[1], &["viewer", "info"]));
    assert_eq!(info["data"]["backend"], "remote");
    assert_eq!(info["data"]["receipt_recovery"], true);
    create(&f, &id, "first", None);
    create(&f, &id, "dependent", Some("FIX-001"));
    let catalog = ok(request(
        &f.clients[1],
        &["viewer", "projects", "--request-file", "-"],
        json!({"limit":1,"state":"all"}),
    ));
    assert_eq!(catalog["data"]["items"][0]["project_id"], id);
    assert_eq!(catalog["data"]["items"][0]["roots"], json!([]));
    let bound = ok(request(
        &f.clients[0],
        &["viewer", "projects", "--request-file", "-"],
        json!({"state":"all"}),
    ));
    assert_eq!(
        bound["data"]["items"][0]["roots"][0],
        f.root
            .path()
            .join("workspace")
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .as_ref()
    );
    let tasks = ok(request(
        &f.clients[1],
        &["--project", &id, "viewer", "tasks", "--request-file", "-"],
        json!({"limit":200,"statuses":["todo"]}),
    ));
    assert_eq!(tasks["data"]["total_count"], 2);
    assert_eq!(tasks["data"]["items"][1]["waiting_dependency_count"], 1);
    let shown = ok(run(
        &f.clients[1],
        &["--project", &id, "viewer", "show", "FIX-001"],
    ));
    assert_eq!(shown["data"]["body"], "complete body Ω");
    assert!(shown["data"]["created_ms"].is_number());
    let receipt = Uuid::new_v4().to_string();
    ok(request(
        &f.clients[1],
        &["--project", &id, "viewer", "update", "--request-file", "-"],
        json!({"id":1,"expect_version":1,"changes":{"title":"viewer change"},"request_id":receipt}),
    ));
    ok(run(&f.clients[1], &["viewer", "acknowledge", &receipt]));
    let history = ok(run(
        &f.clients[0],
        &["--project", &id, "history", "FIX-001", "--event", "3"],
    ));
    assert_eq!(
        history["data"]["items"][0]["attribution"]["harness"],
        "viewer"
    );
    assert!(history["data"]["items"][0]["attribution"]["session_id"].is_null());
}
#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn receipt_survives_lost_cli_ack_and_replay_precedes_a_later_external_edit() {
    let f = Fixture::new();
    let id = f.project().to_string();
    create(&f, &id, "first", None);
    let receipt = Uuid::new_v4().to_string();
    f.drop_write.store(true, Ordering::SeqCst);
    let lost = request(
        &f.clients[1],
        &["--project", &id, "viewer", "update", "--request-file", "-"],
        json!({"id":1,"expect_version":1,"changes":{"title":"original"},"request_id":receipt}),
    );
    assert_eq!(lost.status.code(), Some(5));
    assert!(
        run(&f.clients[1], &["viewer", "acknowledge", &receipt])
            .status
            .code()
            != Some(0)
    );
    ok(run(
        &f.clients[0],
        &[
            "--project",
            &id,
            "update",
            "FIX-001",
            "--expect-version",
            "2",
            "--title",
            "newer",
        ],
    ));
    let replay = ok(run(&f.clients[1], &["viewer", "reconcile", &receipt]));
    assert_eq!(replay["data"]["version"], 2);
    assert_eq!(replay["data"]["task_state"]["detail"]["title"], "original");
    assert_eq!(replay["data"]["task_state"]["row"]["version"], 2);
    let recovery = ok(run(&f.clients[1], &["viewer", "recovery"]));
    assert_eq!(recovery["data"]["items"][0]["request_id"], receipt);
    assert_eq!(recovery["data"]["items"][0]["outcome_known"], true);
    ok(run(&f.clients[1], &["viewer", "acknowledge", &receipt]));
    let shown = ok(run(
        &f.clients[1],
        &["--project", &id, "viewer", "show", "1"],
    ));
    assert_eq!(shown["data"]["version"], 3);
    assert_eq!(shown["data"]["title"], "newer");
    // HTTP acknowledgement is known, but loss of the CLI stdout still leaves recovery evidence.
    let next = Uuid::new_v4().to_string();
    ok(request(
        &f.clients[1],
        &["--project", &id, "viewer", "update", "--request-file", "-"],
        json!({"id":1,"expect_version":3,"changes":{"title":"confirmed"},"request_id":next}),
    ));
    let pending = ok(run(&f.clients[1], &["viewer", "recovery"]));
    assert_eq!(pending["data"]["items"][0]["request_id"], next);
    ok(run(&f.clients[1], &["viewer", "acknowledge", &next]));
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn viewer_save_status_and_done_return_committed_state_in_one_signed_request() {
    let f = Fixture::new_binary();
    let project = f.project().to_string();
    create(&f, &project, "before", None);
    for (index, changes) in [
        json!({"title":"edited"}),
        json!({"status":"blocked"}),
        json!({"status":"done"}),
    ]
    .into_iter()
    .enumerate()
    {
        let receipt = Uuid::new_v4().to_string();
        let before = f.gateway.requests();
        let reply = ok(request(
            &f.clients[0],
            &[
                "--project",
                &project,
                "viewer",
                "update",
                "--request-file",
                "-",
            ],
            json!({"id":1,"expect_version":index+1,"changes":changes,"request_id":receipt}),
        ));
        assert_eq!(
            f.gateway.requests() - before,
            1,
            "one signed request per viewer update"
        );
        let data = &reply["data"];
        assert_eq!(data["task_state"]["detail"]["title"], "edited");
        assert_eq!(data["task_state"]["detail"]["version"], index + 2);
        assert_eq!(data["task_state"]["row"]["status"], data["status"]);
        assert_eq!(data["task_state"]["row"]["version"], index + 2);
        assert_eq!(data["task_state"]["has_dependents"], false);
        ok(run(&f.clients[0], &["viewer", "acknowledge", &receipt]));
        assert_eq!(
            f.gateway.requests() - before,
            1,
            "acknowledgement is local only"
        );
    }
}
#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn blocked_completion_remains_refused_after_prerequisite_changes_and_archive_is_shared() {
    let f = Fixture::new();
    let id = f.project().to_string();
    create(&f, &id, "prerequisite", None);
    create(&f, &id, "dependent", Some("1"));
    let receipt = Uuid::new_v4().to_string();
    let refused = request(
        &f.clients[1],
        &["--project", &id, "viewer", "update", "--request-file", "-"],
        json!({"id":2,"expect_version":1,"changes":{"status":"done"},"request_id":receipt}),
    );
    assert_eq!(refused.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert!(!error["error"]["open_prerequisites"]["prerequisites"]
        .as_array()
        .unwrap()
        .is_empty());
    ok(run(
        &f.clients[0],
        &[
            "--project",
            &id,
            "update",
            "1",
            "--expect-version",
            "1",
            "--status",
            "done",
        ],
    ));
    assert_eq!(
        run(&f.clients[1], &["viewer", "reconcile", &receipt])
            .status
            .code(),
        Some(2)
    );
    ok(run(&f.clients[1], &["viewer", "acknowledge", &receipt]));
    let archived = Uuid::new_v4().to_string();
    ok(run(
        &f.clients[1],
        &[
            "--project",
            &id,
            "viewer",
            "archive",
            "--request-id",
            &archived,
        ],
    ));
    ok(run(&f.clients[1], &["viewer", "acknowledge", &archived]));
    let catalog = ok(request(
        &f.clients[0],
        &["viewer", "projects", "--request-file", "-"],
        json!({"state":"archived"}),
    ));
    assert_eq!(catalog["data"]["total_count"], 1);
    ok(run(
        &f.clients[0],
        &[
            "--project",
            &id,
            "update",
            "2",
            "--expect-version",
            "1",
            "--title",
            "active again",
        ],
    ));
    assert_eq!(
        ok(request(
            &f.clients[1],
            &["viewer", "projects", "--request-file", "-"],
            json!({"state":"archived"})
        ))["data"]["total_count"],
        0
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn remote_pages_reject_stale_tokens_and_bound_client_roots_are_searchable() {
    let f = Fixture::new();
    let id = f.project().to_string();
    create(&f, &id, "first", None);
    create(&f, &id, "second", None);
    let page = ok(request(
        &f.clients[1],
        &["--project", &id, "viewer", "tasks", "--request-file", "-"],
        json!({"limit":1}),
    ));
    let token = page["data"]["snapshot"].clone();
    assert_eq!(page["data"]["has_more"], true);
    create(&f, &id, "third", None);
    let stale = request(
        &f.clients[1],
        &["--project", &id, "viewer", "tasks", "--request-file", "-"],
        json!({"limit":1,"offset":1,"snapshot":token}),
    );
    assert_ne!(stale.status.code(), Some(0));
    // Bound roots are canonical; a Windows temp path may use an 8.3 alias.
    let root_query = f.root.path().canonicalize().unwrap();
    for query in [
        root_query.to_string_lossy().to_string(),
        format!("absent-project|{}", root_query.to_string_lossy()),
    ] {
        let local = ok(request(
            &f.clients[0],
            &["viewer", "projects", "--request-file", "-"],
            json!({"query":query,"state":"all"}),
        ));
        assert_eq!(local["data"]["total_count"], 1);
        let remote = ok(request(
            &f.clients[1],
            &["viewer", "projects", "--request-file", "-"],
            json!({"query":query,"state":"all"}),
        ));
        assert_eq!(remote["data"]["total_count"], 0);
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn offline_reads_never_fall_back_and_pending_ack_requires_matching_confirmation() {
    let f = Fixture::new();
    let id = f.project().to_string();
    create(&f, &id, "first", None);
    let receipt = Uuid::new_v4().to_string();
    f.drop_write.store(true, Ordering::SeqCst);
    let lost = request(
        &f.clients[1],
        &["--project", &id, "viewer", "update", "--request-file", "-"],
        json!({"id":1,"expect_version":1,"changes":{"title":"saved"},"request_id":receipt}),
    );
    assert_eq!(lost.status.code(), Some(5));
    let store = tasks_cli::remote::pending::PendingStore::new(&f.clients[1]).unwrap();
    let pending = store.load(Uuid::parse_str(&receipt).unwrap()).unwrap();
    assert!(store.confirmation(&pending).unwrap().is_none());
    assert!(
        run(&f.clients[1], &["viewer", "acknowledge", &receipt])
            .status
            .code()
            != Some(0)
    );
    let other = Uuid::new_v4().to_string();
    assert_ne!(
        run(&f.clients[1], &["viewer", "acknowledge", &other])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(store.list().unwrap().len(), 1);
    drop(f.gateway);
    let local = f.clients[1].join("projects").join(&id);
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(local.join("TASKS.sqlite"), b"poison").unwrap();
    let read = run(&f.clients[1], &["--project", &id, "viewer", "show", "1"]);
    assert_eq!(read.status.code(), Some(5));
    assert_eq!(
        std::fs::read(local.join("TASKS.sqlite")).unwrap(),
        b"poison"
    );
    assert_eq!(store.list().unwrap().len(), 1);
}
