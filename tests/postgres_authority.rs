#![cfg(feature = "server")]
mod support;
use postgres::Client;
use support::pg::{test_schema, Schema};
use support::{
    https::{HttpBackend, Reply, TlsFixture},
    remote_fixture::{ok, run},
};
use tasks_cli::server::{postgres as authority, transport::ServiceState};
use uuid::Uuid;

fn seed_signed_projects(
    schema: &Schema,
    client: &std::path::Path,
    keys: [&str; 2],
    title: &str,
    body: &str,
) -> (Uuid, Uuid, [String; 2]) {
    std::fs::create_dir(client).unwrap();
    let key_dir = client.join("key");
    let reg = ok(run(
        client,
        &["remote", "keygen", "--directory", key_dir.to_str().unwrap()],
    ));
    let server = schema.open();
    let id = server.server_id();
    let credential = server
        .register(&serde_json::from_value(reg).unwrap())
        .unwrap();
    let backend = HttpBackend::new(ServiceState::new(server));
    let gateway = TlsFixture::new("localhost", false, Reply::Proxy(backend.address));
    tasks_cli::remote::config::save(
        client,
        &tasks_cli::remote::config::Profile::Remote {
            server_url: gateway.url(),
            server_id: id,
            credential_id: credential,
            credential_file: key_dir.join("signing-key.pem"),
            private_ca: gateway.options().private_ca,
            connect_timeout_seconds: 5,
            request_timeout_seconds: 30,
        },
    )
    .unwrap();
    let file = client.join("body.txt");
    std::fs::write(&file, body).unwrap();
    let ids = keys.map(|key| {
        let path = client.join(format!("{key} name"));
        std::fs::create_dir(&path).unwrap();
        let response = ok(run(
            client,
            &["init", "--root", path.to_str().unwrap(), "--key", key],
        ));
        let project = response["project_id"].as_str().unwrap();
        ok(run(
            client,
            &[
                "--project",
                project,
                "create",
                "--title",
                title,
                "--status",
                "todo",
                "--body-file",
                file.to_str().unwrap(),
            ],
        ));
        project.to_owned()
    });
    (id, credential, ids)
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_admin() {
    let temp = support::temp::TempDir::new();
    let (mut schema, cfg) = test_schema(temp.path());
    let admin = |name| {
        support::process::command(env!("CARGO_BIN_EXE_tasks-server"))
            .env("TASKS_PG_CONFIG", &cfg)
            .env("TASKS_NO_SENTRY", "1")
            .current_dir(temp.path())
            .args(["admin", name])
            .output()
            .unwrap()
    };
    let init = admin("init");
    assert!(
        init.status.success(),
        "{}",
        String::from_utf8_lossy(&init.stderr)
    );
    let id = serde_json::from_slice::<serde_json::Value>(&init.stdout).unwrap()["server_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!Uuid::parse_str(&id).unwrap().is_nil());
    assert!(
        schema
            .0
            .query_one("SELECT to_regclass('tasks_schema') IS NOT NULL", &[])
            .unwrap()
            .get::<_, bool>(0),
        "native setup must install the schema marker"
    );
    assert!(!admin("init").status.success());
    let migrated = admin("migrate");
    assert!(migrated.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&migrated.stdout).unwrap()["server_id"],
        id
    );
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
    schema
        .0
        .batch_execute("ALTER TABLE events DISABLE TRIGGER immutable")
        .unwrap();
    assert!(!admin("info").status.success());
    assert!(!admin("migrate").status.success());
    schema
        .0
        .batch_execute("ALTER TABLE events ENABLE TRIGGER immutable")
        .unwrap();
    assert!(schema.0.execute("DELETE FROM admin_events", &[]).is_err());
    schema
        .0
        .execute("UPDATE tasks_schema SET version=999999", &[])
        .unwrap();
    assert!(!admin("migrate").status.success());
    assert!(!admin("info").status.success());
    assert_eq!(
        schema
            .0
            .query_one("SELECT version FROM tasks_schema", &[])
            .unwrap()
            .get::<_, i32>(0),
        999999
    );
    assert_eq!(std::fs::read_dir(temp.path()).unwrap().count(), 1);
}

fn authority_rows(db: &mut Client) -> Vec<Vec<String>> {
    ["server_identity","credentials","admin_events","replay_nonces","project","projects",
     "tasks","dependencies","task_labels","events","metadata_events","imports","mutation_receipts",
     "attachment_blobs","task_attachments","links","link_receipts"].iter().map(|name| {
        let rows: Vec<_> = db.query(&format!("SELECT row_to_json(t)::text FROM {name} t ORDER BY row_to_json(t)::text COLLATE \"C\""),&[]).unwrap()
           .into_iter().map(|row|row.get::<_,String>(0)).collect();
        assert!(!rows.is_empty(), "missing fixture for {name}");
        rows
    }).collect()
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_admin_upgrade_populated() {
    let temp = support::temp::TempDir::new();
    let (mut schema, cfg) = test_schema(temp.path());
    let id = Uuid::new_v4();
    schema
        .0
        .batch_execute(include_str!("../src/server/postgres.sql"))
        .unwrap();
    schema
        .0
        .execute(
            "INSERT INTO server_identity VALUES (1,$1)",
            &[&id.to_string()],
        )
        .unwrap();
    schema.0.batch_execute("INSERT INTO credentials VALUES ('10000000-0000-4000-8000-000000000001',decode(repeat('00',32),'hex'),'actor','A','20000000-0000-4000-8000-000000000001','I',1);
        INSERT INTO replay_nonces SELECT credential_id,'abc',123 FROM credentials;
        INSERT INTO admin_events VALUES (1,'initialize',NULL,'os',NULL,'2026-01-01');
        INSERT INTO project VALUES ('40000000-0000-4000-8000-000000000001','rules',1,3,'OLD');
        INSERT INTO projects SELECT project_id,'legacy' FROM project;
        INSERT INTO tasks SELECT project_id,i,'task',decode('610062','hex'),'todo',1,1,1,'P2' FROM project,generate_series(1,2) i;
        INSERT INTO dependencies SELECT project_id,2,1 FROM project;
        INSERT INTO task_labels SELECT project_id,1,'label' FROM project;
        INSERT INTO events SELECT project_id,id,id,'task','create',1,1,'{}',NULL FROM tasks;
        INSERT INTO metadata_events SELECT project_id,1,'create',1,'{}','{}' FROM project;
        INSERT INTO imports SELECT project_id,'digest','name','bytes','{}',1 FROM project;
        INSERT INTO mutation_receipts SELECT project_id,'req','actor','client','route','hash',409,'{}' FROM project;
        INSERT INTO attachment_blobs SELECT project_id,1,'sha',3,'raw',3,1,'abc' FROM project;
        INSERT INTO task_attachments SELECT project_id,1,1,1,'file','file','text/plain',1,1,NULL,NULL FROM project;
        INSERT INTO links(project_id,task_id,kind,url) SELECT project_id,1,'issue','https://example.org' FROM project;
        INSERT INTO link_receipts(request_id,actor_id,installation_id,route,payload_sha256,status,response_json)
           VALUES('req','actor','client','route','hash',200,'{}')").unwrap();
    let before = authority_rows(&mut schema.0);
    let root = temp.path().join("server");
    assert!(
        authority::open(&cfg).is_err(),
        "missing version must refuse startup"
    );
    assert!(!root.exists());
    schema
        .0
        .batch_execute("DROP INDEX task_events; CREATE INDEX task_events ON events(task_id)")
        .unwrap();
    assert!(
        authority::migrate(&cfg).is_err(),
        "wrong index cannot be marked usable"
    );
    assert!(schema
        .0
        .query_one("SELECT to_regclass('tasks_schema') IS NULL", &[])
        .unwrap()
        .get::<_, bool>(0));
    schema.0.batch_execute("DROP INDEX task_events").unwrap();
    for _ in 0..2 {
        assert_eq!(
            authority::migrate(&cfg).unwrap()["server_id"],
            id.to_string()
        );
        assert_eq!(before, authority_rows(&mut schema.0));
        assert_eq!(
            schema.0.query_one("SELECT entries FROM replay_usage WHERE credential_id='10000000-0000-4000-8000-000000000001'", &[]).unwrap().get::<_,i64>(0),
            1, "migration preserves and accounts for existing nonces, including revoked credentials"
        );
    }
    assert_eq!(authority::open(&cfg).unwrap().server_id(), id);
    assert_eq!(
        schema
            .0
            .query_one("SELECT body FROM tasks WHERE id=2", &[])
            .unwrap()
            .get::<_, Vec<u8>>(0),
        b"a\0b"
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_admin_quoted_schema() {
    let temp = support::temp::TempDir::new();
    let (mut schema, cfg) = test_schema(temp.path());
    let quoted = format!("\"Mixed{}\"", Uuid::new_v4().simple());
    schema
        .0
        .batch_execute(&format!("ALTER SCHEMA {} RENAME TO {quoted}", schema.1))
        .unwrap();
    let config = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace(&schema.1, &quoted);
    schema.1 = quoted;
    std::fs::write(&cfg, config).unwrap();
    let id = authority::initialize(&cfg).unwrap();
    assert_eq!(
        authority::migrate(&cfg).unwrap()["server_id"],
        id.to_string()
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG pointing to a dedicated PostgreSQL 19 development database"]
fn serve_restart_and_reconcile() {
    let temp = support::temp::TempDir::new();
    let mut schema = Schema::new(temp.path());
    let cfg = &schema.2;
    let client = temp.path().join("client");
    let keys = client.join("key");
    let (id, credential, ids) = seed_signed_projects(
        &schema,
        &client,
        ["FIX", "WEB"],
        "original",
        "Long body \0\u{03a9}",
    );
    let old = schema.open();
    let extra = old.register(&old.credential(credential).unwrap()).unwrap();
    for token in [credential, extra] {
        for nonce in ["z", "A", "_", "Z", "-"] {
            old.consume_nonce(token, nonce, 1120, 1000).unwrap();
        }
    }
    drop(old);
    authority::migrate(cfg).unwrap();
    let mut lost = String::new();
    for round in 0..2 {
        let server = authority::open(cfg).unwrap();
        assert_eq!(server.server_id(), id);
        assert!(authority::open(cfg).is_err());
        let state = ServiceState::new(server);
        let backend = HttpBackend::new(state.clone());
        let loss = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gateway = TlsFixture::new(
            "localhost",
            false,
            Reply::ProxyWithLoss {
                address: backend.address,
                drop_next_mutation: loss.clone(),
                truncate_next_export: Default::default(),
                substitute_next_mutation: Default::default(),
            },
        );
        let profile = tasks_cli::remote::config::Profile::Remote {
            server_url: gateway.url(),
            server_id: id,
            credential_id: credential,
            credential_file: keys.join("signing-key.pem"),
            private_ca: gateway.options().private_ca,
            connect_timeout_seconds: 5,
            request_timeout_seconds: 30,
        };
        tasks_cli::remote::config::save(&client, &profile).unwrap();
        let exec = |args: &[&str]| ok(run(&client, args))["data"].clone();
        assert_eq!(
            exec(&["--project", &ids[0], "show", "1"])["body"],
            "Long body \0\u{03a9}"
        );
        assert_eq!(exec(&["projects", "fix"])["items"][0]["name"], "FIX name");
        if round == 0 {
            assert_eq!(exec(&["projects"])["items"].as_array().unwrap().len(), 2);
            exec(&[
                "--project",
                &ids[0],
                "update",
                "1",
                "--expect-version",
                "1",
                "--title",
                "changed",
                "--labels",
                "needs-human",
            ]);
            let body = temp.path().join("body.txt");
            std::fs::write(&body, "attachment proof Ω").unwrap();
            exec(&[
                "--project",
                &ids[0],
                "create",
                "--title",
                "child",
                "--body-file",
                body.to_str().unwrap(),
                "--deps",
                "1",
                "--labels",
                "one,two",
            ]);
            exec(&[
                "--project",
                &ids[0],
                "attachment",
                "add",
                "FIX-002",
                "--expect-version",
                "1",
                "--file",
                body.to_str().unwrap(),
            ]);
            let stale = run(
                &client,
                &[
                    "--project",
                    &ids[0],
                    "update",
                    "1",
                    "--expect-version",
                    "1",
                    "--title",
                    "stale",
                ],
            );
            assert_eq!(stale.status.code(), Some(4));
            let workspace = temp.path().join("workspace");
            std::fs::create_dir(&workspace).unwrap();
            exec(&[
                "init",
                "--root",
                workspace.to_str().unwrap(),
                "--key",
                "NEW",
            ]);
            let published = exec(&["projects", "NEW"])["items"][0]["project_id"]
                .as_str()
                .unwrap()
                .to_string();
            assert_eq!(
                exec(&["--project", &published, "project-key"])["project_key"],
                "NEW"
            );
            exec(&["link", "FIX-1", "WEB-1"]);
            exec(&["--project", &ids[1], "project-key", "--set", "SITE"]);
            assert_eq!(exec(&["links", "FIX-1"])["items"][0]["target"], "SITE-001");
            exec(&["--project", &ids[1], "project-key", "--set", "WEB"]);
            exec(&[
                "link",
                "FIX-1",
                "https://example.test/1",
                "--kind",
                "evidence",
            ]);
            loss.store(true, std::sync::atomic::Ordering::SeqCst);
            let output = run(&client, &["link", "WEB-1", "https://example.test/2"]);
            assert!(!output.status.success());
            lost = serde_json::from_slice::<serde_json::Value>(&output.stderr).unwrap()["error"]
                ["request_id"]
                .as_str()
                .unwrap()
                .to_string();
        } else {
            exec(&["remote", "reconcile", &lost]);
            let child = exec(&["--project", &ids[0], "show", "2"]);
            assert_eq!(child["attachments"].as_array().unwrap().len(), 1);
            assert_eq!(child["labels"], serde_json::json!(["one", "two"]));
            assert_eq!(child["dependency_summaries"][0]["id"], 1);
            exec(&[
                "--project",
                &ids[0],
                "attachment",
                "detach",
                "FIX-002",
                "A1",
                "--expect-version",
                "2",
            ]);
            exec(&[
                "--project",
                &ids[0],
                "update",
                "2",
                "--expect-version",
                "3",
                "--clear-deps",
                "--clear-labels",
            ]);
            let web = exec(&["links", "WEB-1"]);
            assert_eq!(web["items"].as_array().unwrap().len(), 2);
            assert_eq!(web["items"][0]["target"], "FIX-001");
            exec(&["unlink", "WEB-1", &web["items"][0]["id"].to_string()]);
            assert_eq!(
                exec(&["links", "FIX-1"])["items"].as_array().unwrap().len(),
                1
            );
            assert_eq!(exec(&["--project", &ids[0], "show", "1"])["version"], 2);
        }
        assert_eq!(exec(&["projects"])["items"].as_array().unwrap().len(), 3);
        let report = exec(&["report", "--limit", "1"]);
        assert_eq!(report["changes_more"], true);
        assert_eq!(report["decisions"][0]["display_id"], "FIX-001");
        assert_eq!(report["decisions"][0]["title"], "changed");
        assert_eq!(
            exec(&["report", "--limit", "1", "--decisions-offset", "1"])["decisions"],
            serde_json::json!([])
        );
        if round == 1 {
            let req = Uuid::new_v4().to_string();
            exec(&[
                "--project",
                &ids[0],
                "viewer",
                "archive",
                "--request-id",
                &req,
            ]);
            exec(&["viewer", "acknowledge", &req]);
            assert_eq!(exec(&["projects", "FIX"])["items"][0]["archived"], true);
            assert_eq!(exec(&["report"])["decisions"], serde_json::json!([]));
        }
        drop(gateway);
        drop(backend);
        drop(state);
    }
    let after = authority::open(cfg).unwrap();
    let reg = after.credential(credential).unwrap();
    let extra = after.register(&reg).unwrap();
    after.revoke(extra).unwrap();
    assert!(after.credential(extra).is_err());
    drop(after);
    for table in ["dependencies", "task_labels", "task_attachments"] {
        let filter = match table {
            "task_labels" => "WHERE task_id=2",
            "task_attachments" => "WHERE detached_event_id IS NULL",
            _ => "",
        };
        assert_eq!(
            schema
                .0
                .query_one(
                    &format!("SELECT count(*) FROM {}.{table} {filter}", schema.1),
                    &[]
                )
                .unwrap()
                .get::<_, i64>(0),
            0
        );
    }
    assert_eq!(
        schema
            .0
            .query_one(
                &format!("SELECT count(*) FROM {}.link_receipts", schema.1),
                &[]
            )
            .unwrap()
            .get::<_, i64>(0),
        4
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG pointing to a dedicated PostgreSQL 19 development database"]
fn direct_pg_reads_writes_and_nonce_lifecycle() {
    let temp = support::temp::TempDir::new();
    let schema = Schema::new(temp.path());
    let client = temp.path().join("client");
    let keys = client.join("key");
    let (id, credential, ids) =
        seed_signed_projects(&schema, &client, ["ALP", "BET"], "alpha title", "body text");
    let server = schema.open();
    // 2. Atomic consume_nonce CTE: fresh, replay, expired reuse, and revocation.
    server
        .consume_nonce(credential, "n_fresh", 1120, 1000)
        .unwrap();
    assert!(server
        .consume_nonce(credential, "n_fresh", 1120, 1000)
        .is_err());
    server.consume_nonce(credential, "n_exp", 500, 400).unwrap();
    // Expired row (500 < 1000 - 30) may be reused without failing.
    server
        .consume_nonce(credential, "n_exp", 1120, 1000)
        .unwrap();
    let extra = server
        .register(&server.credential(credential).unwrap())
        .unwrap();
    // Warm credential cache, then revoke and verify immediate rejection.
    assert!(server.credential(extra).is_ok());
    server.revoke(extra).unwrap();
    assert!(server.credential(extra).is_err());
    assert!(server
        .consume_nonce(extra, "after_revoke", 1120, 1000)
        .is_err());

    let state = ServiceState::new(server);
    let backend = HttpBackend::new(state.clone());
    let gateway = TlsFixture::new("localhost", false, Reply::Proxy(backend.address));
    let profile = tasks_cli::remote::config::Profile::Remote {
        server_url: gateway.url(),
        server_id: id,
        credential_id: credential,
        credential_file: keys.join("signing-key.pem"),
        private_ca: gateway.options().private_ca,
        connect_timeout_seconds: 5,
        request_timeout_seconds: 30,
    };
    tasks_cli::remote::config::save(&client, &profile).unwrap();
    let exec = |args: &[&str]| ok(run(&client, args))["data"].clone();

    // 3. Direct PG reads (projects, viewer projects, history, project-history, enrich/titles)
    assert_eq!(exec(&["projects"])["items"].as_array().unwrap().len(), 2);
    let vp_req = temp.path().join("vp.json");
    std::fs::write(&vp_req, r#"{"state":"all","limit":50}"#).unwrap();
    let vp = exec(&[
        "viewer",
        "projects",
        "--request-file",
        vp_req.to_str().unwrap(),
    ]);
    assert_eq!(vp["total_count"], 2);
    let hist = exec(&["--project", &ids[0], "history", "ALP-001"]);
    assert_eq!(hist["items"].as_array().unwrap().len(), 1);
    let ev = exec(&["--project", &ids[0], "history", "ALP-001", "--event", "1"]);
    assert_eq!(ev["items"][0]["snapshot"]["title"], "alpha title");
    let ph = exec(&["--project", &ids[0], "project-history"]);
    assert!(!ph["items"].as_array().unwrap().is_empty());
    let enrich_in = temp.path().join("enrich.txt");
    std::fs::write(&enrich_in, "See ALP-001 and BET-001").unwrap();
    let enriched = run(
        &client,
        &[
            "--project",
            &ids[0],
            "enrich",
            "--file",
            enrich_in.to_str().unwrap(),
        ],
    );
    assert!(enriched.status.success());
    let enriched_text = String::from_utf8(enriched.stdout).unwrap();
    assert!(enriched_text.contains("ALP-001 (alpha title)"));
    assert!(enriched_text.contains("BET-001 (alpha title)"));

    // 4. Write + upload + download + export on project 0: verify native storage.
    exec(&[
        "--project",
        &ids[0],
        "update",
        "1",
        "--expect-version",
        "1",
        "--title",
        "updated alpha",
    ]);
    let payload_bytes = b"attachment content verified across PG download\n".repeat(64);
    let att_file = temp.path().join("sample.txt");
    std::fs::write(&att_file, &payload_bytes).unwrap();
    exec(&[
        "--project",
        &ids[0],
        "attachment",
        "add",
        "ALP-001",
        "--expect-version",
        "2",
        "--file",
        att_file.to_str().unwrap(),
    ]);

    // Download directly from PostgreSQL and verify exact bytes.
    let get_out = exec(&["--project", &ids[0], "attachment", "get", "ALP-001", "A1"]);
    let downloaded_path = get_out["items"][0]["path"].as_str().unwrap();
    assert_eq!(std::fs::read(downloaded_path).unwrap(), payload_bytes);

    // Verify history after update & attach reads full events from PostgreSQL,
    // including paged history (`--after`/`--limit`) predecessor diffing.
    let hist_after = exec(&["--project", &ids[0], "history", "ALP-001"]);
    assert_eq!(hist_after["items"].as_array().unwrap().len(), 3);
    assert_eq!(
        hist_after["items"][1]["changed_fields"],
        serde_json::json!(["title"])
    );
    let hist_page2 = exec(&[
        "--project",
        &ids[0],
        "history",
        "ALP-001",
        "--after",
        "1",
        "--limit",
        "1",
    ]);
    assert_eq!(hist_page2["items"].as_array().unwrap().len(), 1);
    assert_eq!(hist_page2["items"][0]["event_id"], 2);
    assert_eq!(
        hist_page2["items"][0]["changed_fields"],
        serde_json::json!(["title"])
    );
    assert_eq!(hist_page2["has_more"], true);

    // Verify buffered streaming export succeeds and matches content.
    let export_out = temp.path().join("export.md");
    exec(&[
        "--project",
        &ids[0],
        "export",
        "--out",
        export_out.to_str().unwrap(),
    ]);
    let exported = std::fs::read_to_string(&export_out).unwrap();
    assert!(exported.contains("updated alpha"));
    assert!(exported.contains("sample.txt"));

    drop(gateway);
    drop(backend);
    drop(state);
}

fn decode_chunked(mut raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = raw.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&raw[..pos])
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .trim();
        let size = usize::from_str_radix(size_str, 16).unwrap();
        raw = &raw[pos + 2..];
        if size == 0 {
            break;
        }
        out.extend_from_slice(&raw[..size]);
        raw = &raw[size + 2..];
    }
    out
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG pointing to a dedicated PostgreSQL 19 development database"]
fn pg_concurrency_foreign_keys_and_pagination() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;

    let temp = support::temp::TempDir::new();
    let mut schema = Schema::new(temp.path());
    let client = temp.path().join("client");
    let keys = client.join("key");
    let (id, credential, ids) = seed_signed_projects(
        &schema,
        &client,
        ["ALP", "BET"],
        "original title",
        "first body",
    );
    // Fill the export channel and socket buffers before the concurrent update.
    schema
        .0
        .execute(
            "INSERT INTO tasks SELECT $1,n,'bulk '||n,$2,'todo',1,n,n,'P2'
        FROM generate_series(2,42) n",
            &[
                &ids[0],
                &"Export snapshot concurrency verification payload line.\n"
                    .repeat(1200)
                    .as_bytes(),
            ],
        )
        .unwrap();
    schema
        .0
        .execute(
            "UPDATE project SET next_task_number=43 WHERE project_id=$1",
            &[&ids[0]],
        )
        .unwrap();
    let server = schema.open();
    let state = ServiceState::new(server);
    let backend = HttpBackend::new(state.clone());
    let gateway = TlsFixture::new("localhost", false, Reply::Proxy(backend.address));
    let profile = tasks_cli::remote::config::Profile::Remote {
        server_url: gateway.url(),
        server_id: id,
        credential_id: credential,
        credential_file: keys.join("signing-key.pem"),
        private_ca: gateway.options().private_ca,
        connect_timeout_seconds: 5,
        request_timeout_seconds: 30,
    };
    tasks_cli::remote::config::save(&client, &profile).unwrap();
    let exec = |args: &[&str]| ok(run(&client, args))["data"].clone();

    // --- R2: foreign project keys resolve owner ---
    let foreign_show = run(&client, &["--project", &ids[0], "show", "BET-001"]);
    assert_eq!(foreign_show.status.code(), Some(3));
    let show_err = String::from_utf8(foreign_show.stderr).unwrap();
    assert!(
        show_err.contains("belongs to project") && show_err.contains(&ids[1]),
        "expected foreign owner in show error, got: {show_err}"
    );
    let foreign_dep = run(
        &client,
        &[
            "--project",
            &ids[0],
            "update",
            "1",
            "--expect-version",
            "1",
            "--deps",
            "BET-001",
        ],
    );
    assert_eq!(foreign_dep.status.code(), Some(3));
    let dep_err = String::from_utf8(foreign_dep.stderr).unwrap();
    assert!(
        dep_err.contains("belongs to project") && dep_err.contains(&ids[1]),
        "expected foreign owner in update error, got: {dep_err}"
    );
    // A rename must affect subsequent foreign-key lookups immediately.
    exec(&["--project", &ids[1], "project-key", "--set", "GAM"]);
    let renamed_show = run(&client, &["--project", &ids[0], "show", "GAM-001"]);
    assert_eq!(renamed_show.status.code(), Some(3));
    let renamed_err = String::from_utf8(renamed_show.stderr).unwrap();
    assert!(
        renamed_err.contains("belongs to project") && renamed_err.contains(&ids[1]),
        "expected updated foreign owner GAM, got: {renamed_err}"
    );
    let old_key_show = run(&client, &["--project", &ids[0], "show", "BET-001"]);
    assert_eq!(old_key_show.status.code(), Some(3));
    let old_key_err = String::from_utf8(old_key_show.stderr).unwrap();
    assert!(
        old_key_err.contains("no project has key BET"),
        "old key BET should no longer match, got: {old_key_err}"
    );

    // Pagination survives an unrelated project write.
    let page1_req = temp.path().join("vt_p1.json");
    std::fs::write(&page1_req, r#"{"scope":"all","limit":1,"offset":0}"#).unwrap();
    let p1 = exec(&[
        "--project",
        &ids[0],
        "viewer",
        "tasks",
        "--request-file",
        page1_req.to_str().unwrap(),
    ]);
    let snap = p1["snapshot"].as_str().unwrap().to_string();
    assert_eq!(p1["has_more"], true);

    exec(&["--project", &ids[1], "project-key", "--set", "DEL"]);
    let page2_req = temp.path().join("vt_p2.json");
    std::fs::write(
        &page2_req,
        serde_json::json!({"scope":"all","limit":1,"offset":1,"snapshot":snap}).to_string(),
    )
    .unwrap();
    let p2 = exec(&[
        "--project",
        &ids[0],
        "viewer",
        "tasks",
        "--request-file",
        page2_req.to_str().unwrap(),
    ]);
    assert_eq!(p2["items"].as_array().unwrap().len(), 1);
    assert_ne!(p2["items"][0]["id"], p1["items"][0]["id"]);

    // A real mutation must still invalidate the old snapshot token (exit 4).
    exec(&[
        "--project",
        &ids[0],
        "update",
        "1",
        "--expect-version",
        "1",
        "--title",
        "before-export-title",
    ]);
    let stale_p2 = run(
        &client,
        &[
            "--project",
            &ids[0],
            "viewer",
            "tasks",
            "--request-file",
            page2_req.to_str().unwrap(),
        ],
    );
    assert_eq!(stale_p2.status.code(), Some(4));

    // --- R1: write commits while a streaming export of the same project is paused ---
    let signing_key =
        tasks_cli::remote::credentials::load_key(&keys.join("signing-key.pem")).unwrap();
    let signer = tasks_cli::remote::signing::SigningIdentity {
        credential_id: credential,
        server_id: id,
        key: signing_key,
    };
    let export_path = format!("/v1/projects/{}/export", ids[0]);
    let uri: http::Uri = export_path.parse().unwrap();
    let headers = signer
        .sign_now(&http::Method::GET, &uri, b"", None)
        .unwrap();
    let mut stream = TcpStream::connect(backend.address).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(15)))
        .unwrap();
    let mut req_buf =
        format!("GET {export_path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (k, v) in &headers {
        req_buf.push_str(&format!("{}: {}\r\n", k.as_str(), v.to_str().unwrap()));
    }
    req_buf.push_str("\r\n");
    stream.write_all(req_buf.as_bytes()).unwrap();
    stream.flush().unwrap();

    // Leave the body unread so the export stalls with a PostgreSQL snapshot
    // open while another request commits a newer task version.
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).unwrap();
    assert!(
        status_line.starts_with("HTTP/1.1 200"),
        "expected 200 OK for export, got: {status_line}"
    );
    let mut chunked = false;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        if line.to_ascii_lowercase().starts_with("transfer-encoding:")
            && line.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        }
    }
    // Read body bytes until at least one `chunk` frame has arrived (proving
    // ExportWriter is inside write_markdown's WAL snapshot transaction) while
    // asserting `end` has not arrived yet (stream is genuinely mid-flight).
    let mut raw_body = Vec::new();
    let mut buf = [0u8; 2048];
    loop {
        let n = reader.read(&mut buf).unwrap();
        assert!(n > 0, "export ended prematurely before chunk frame");
        raw_body.extend_from_slice(&buf[..n]);
        let preview = String::from_utf8_lossy(&raw_body);
        if preview.contains("\"kind\":\"chunk\"") {
            assert!(
                !preview.contains("\"kind\":\"end\""),
                "export already finished before concurrent write test"
            );
            break;
        }
    }

    // Concurrent mutation on the SAME project must commit promptly without waiting for the export!
    let updated = exec(&[
        "--project",
        &ids[0],
        "update",
        "1",
        "--expect-version",
        "2",
        "--title",
        "committed-during-export",
    ]);
    assert_eq!(updated["version"], 3);

    // Now drain the paused export stream and confirm it finished cleanly with the pre-update snapshot.
    reader.read_to_end(&mut raw_body).unwrap();
    let body = if chunked {
        decode_chunked(&raw_body)
    } else {
        raw_body
    };
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut saw_begin = false;
    let mut saw_end = false;
    let mut exported_bytes = Vec::new();
    for line in std::str::from_utf8(&body).unwrap().lines() {
        if line.trim().is_empty() {
            continue;
        }
        let frame: serde_json::Value = serde_json::from_str(line).unwrap();
        match frame["kind"].as_str().unwrap() {
            "begin" => saw_begin = true,
            "chunk" => {
                let decoded = STANDARD.decode(frame["data"].as_str().unwrap()).unwrap();
                exported_bytes.extend_from_slice(&decoded);
            }
            "end" => saw_end = true,
            other => panic!("unexpected export frame: {other} ({frame})"),
        }
    }
    let exported_md = String::from_utf8(exported_bytes).unwrap();
    assert!(
        saw_begin && saw_end,
        "export stream must complete begin..end"
    );
    assert!(
        exported_md.contains("before-export-title"),
        "export must preserve its original PostgreSQL snapshot"
    );
    assert!(
        !exported_md.contains("committed-during-export"),
        "export snapshot must not mix in concurrent later writes"
    );
    assert_eq!(
        exec(&["--project", &ids[0], "show", "1"])["title"],
        "committed-during-export"
    );

    drop(gateway);
    drop(backend);
    drop(state);
}

const FIRST: &str = "40000000-0000-4000-8000-000000000001";
const SECOND: &str = "40000000-0000-4000-8000-000000000002";

/// A real signing key, HTTPS proxy and hosted server with no local source data.
struct Hosted {
    client: std::path::PathBuf,
    _gateway: TlsFixture,
    _backend: HttpBackend,
    schema: Schema,
    root: support::temp::TempDir,
}

impl Hosted {
    fn new(seed: impl FnOnce(&mut Client)) -> Self {
        let root = support::temp::TempDir::new();
        let (mut schema, cfg) = test_schema(root.path());
        let server_id = authority::initialize(&cfg).unwrap();
        for (project, key) in [(FIRST, "ALP"), (SECOND, "BET")] {
            schema
                .0
                .execute(
                    "INSERT INTO project VALUES ($1,'rules',1,1,$2)",
                    &[&project, &key],
                )
                .unwrap();
            schema
                .0
                .execute("INSERT INTO projects VALUES ($1,$2)", &[&project, &key])
                .unwrap();
        }
        seed(&mut schema.0);
        let client = root.path().join("client");
        std::fs::create_dir(&client).unwrap();
        let keys = client.join("key");
        let reg = ok(run(
            &client,
            &["remote", "keygen", "--directory", keys.to_str().unwrap()],
        ));
        let server = authority::open(&cfg).unwrap();
        let credential_id = server
            .register(&serde_json::from_value(reg).unwrap())
            .unwrap();
        let backend = HttpBackend::new(ServiceState::new(server));
        let gateway = TlsFixture::new("localhost", false, Reply::Proxy(backend.address));
        tasks_cli::remote::config::save(
            &client,
            &tasks_cli::remote::config::Profile::Remote {
                server_url: gateway.url(),
                server_id,
                credential_id,
                credential_file: keys.join("signing-key.pem"),
                private_ca: gateway.options().private_ca,
                connect_timeout_seconds: 5,
                request_timeout_seconds: 60,
            },
        )
        .unwrap();
        Self {
            client,
            _gateway: gateway,
            _backend: backend,
            schema,
            root,
        }
    }

    fn call(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = vec!["--project", FIRST];
        cmd.extend_from_slice(args);
        run(&self.client, &cmd)
    }

    #[track_caller]
    fn exec(&self, args: &[&str]) -> serde_json::Value {
        ok(self.call(args))["data"].take()
    }

    fn viewer(&self, request: serde_json::Value) -> std::process::Output {
        let path = self.root.path().join("viewer.json");
        std::fs::write(&path, request.to_string()).unwrap();
        self.call(&["viewer", "tasks", "--request-file", path.to_str().unwrap()])
    }

    fn query(&self, request: serde_json::Value) -> reqwest::blocking::RequestBuilder {
        let path = format!("/v1/projects/{FIRST}/query");
        let body = serde_json::to_vec(&request).unwrap();
        let headers = self
            .signer()
            .sign_now(&http::Method::POST, &path.parse().unwrap(), &body, None)
            .unwrap();
        reqwest::blocking::Client::builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .unwrap()
            .post(format!("http://{}{path}", self._backend.address))
            .headers(headers)
            .body(body)
    }

    fn assert_no_project_files(&self) {
        for entry in std::fs::read_dir(self.root.path()).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                assert_eq!(
                    path.file_name().unwrap(),
                    "client",
                    "unexpected server working directory"
                );
            }
        }
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_reads() {
    use serde_json::json;
    let mut f = Hosted::new(|db| {
        db.batch_execute("INSERT INTO tasks SELECT project_id,i,project_key||' title '||i,decode('610062','hex'),
          CASE i WHEN 1 THEN 'to-verify' WHEN 3 THEN 'cancelled' ELSE 'todo' END,1,i,i,'P2'
          FROM project,generate_series(1,7) i;
          UPDATE project SET next_task_number=8;
          INSERT INTO dependencies SELECT project_id,i,i-1 FROM project,unnest(ARRAY[2,4,6]) i;
          INSERT INTO task_labels SELECT project_id,2,lower(project_key) FROM project;
          INSERT INTO task_labels SELECT project_id,7,'needs-human' FROM project;
          INSERT INTO events SELECT project_id,id,id,'task','create',1,1,'{}',NULL FROM tasks;
          INSERT INTO attachment_blobs SELECT project_id,1,encode(sha256('abc'),'hex'),3,'raw',55,1,
             'TASKATT1'::bytea||decode('010000000300000000000000','hex')||sha256('abc')||'abc'::bytea FROM project;
          INSERT INTO task_attachments SELECT project_id,1,2,1,project_key,'text','text/plain',2,1,NULL,NULL FROM project;
          INSERT INTO task_attachments SELECT project_id,2,2,1,'old','text','text/plain',2,1,3,2 FROM project;").unwrap();
    });
    let list = f.exec(&["list", "--limit", "1"]);
    assert_eq!(list["items"][0]["id"], 2);
    assert_eq!(list["items"][0]["labels"], json!(["alp"]));
    assert_eq!(list["items"][0]["deps"], json!([1]));
    assert_eq!(list["items"][0]["attachment_count"], 1);
    let next = f.exec(&["list", "--after", list["next_after"].as_str().unwrap()]);
    assert_eq!(next["items"].as_array().unwrap().len(), 1);
    assert_eq!(next["items"][0]["id"], 5);
    assert_eq!(f.exec(&["list", "--needs-human"])["items"][0]["id"], 7);
    let unlocked = f.exec(&["unlocks"]);
    assert_eq!(unlocked["items"][0]["id"], 5);
    assert_eq!(unlocked["items"][0]["immediately_runnable"], 1);
    let show = f.exec(&["show", "2", "1", "ALP-002", "--rules"]);
    assert_eq!(show["items"].as_array().unwrap().len(), 2);
    assert_eq!(show["items"][0]["body"], "a\0b");
    assert_eq!(
        show["items"][0]["dependency_summaries"][0]["display_id"],
        "ALP-001"
    );
    assert_eq!(show["items"][0]["attachments"][0]["name"], "ALP");
    assert_eq!(show["rules"], "rules");
    assert_eq!(f.call(&["show", "1", "111"]).status.code(), Some(3));
    let page = f.exec(&["attachment", "list", "2", "--all", "--limit", "1"]);
    assert_eq!(page["next_after"], "A1");
    assert_eq!(
        f.exec(&["attachment", "list", "2", "--all", "--after", "A1"])["items"][0]["detached_ms"],
        2
    );
    assert_eq!(f.exec(&["viewer", "show", "2"])["deps"], json!([1]));
    let waiting = ok(f.viewer(json!({"readiness":"waiting","sort":"id"})));
    assert_eq!(waiting["data"]["total_count"], 3);
    assert_eq!(waiting["data"]["items"][0]["verifying_dependency_count"], 1);
    let ready = ok(f.viewer(json!({"readiness":"runnable","labels":["ALP"]})));
    assert_eq!(ready["data"]["total_count"], 1);
    assert_eq!(ready["data"]["items"][0]["id"], 2);
    let foreign = f.call(&["show", "BET-002"]);
    assert_eq!(foreign.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&foreign.stderr).contains(SECOND));
    assert_eq!(
        ok(f.viewer(json!({"query":"ALP-002"})))["data"]["total_count"],
        1
    );
    let sorted = ok(f.viewer(json!({"scope":"all","sort":"title","direction":"desc","limit":2})));
    assert_eq!(sorted["data"]["items"][0]["id"], 7);
    assert_eq!(sorted["data"]["items"][1]["id"], 6);
    let empty = ok(f.viewer(json!({"scope":"all","offset":20})));
    assert_eq!(empty["data"]["total_count"], 7);
    assert_eq!(empty["data"]["items"], json!([]));
    let mismatched =
        f.viewer(json!({"scope":"all","offset":2,"snapshot":sorted["data"]["snapshot"]}));
    assert_eq!(mismatched.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&mismatched.stderr).contains("stale_snapshot"));
    let first = ok(f.viewer(json!({"limit":1})));
    let second = json!({"limit":1,"offset":1,"snapshot":first["data"]["snapshot"]});
    assert_eq!(ok(f.viewer(second.clone()))["data"]["items"][0]["id"], 2);
    assert_eq!(
        f.schema
            .0
            .query_one("SELECT COUNT(*) FROM tasks", &[])
            .unwrap()
            .get::<_, i64>(0),
        14
    );
    f.assert_no_project_files();
    f.exec(&["update", "2", "--expect-version", "1", "--title", "changed"]);
    let stale = f.viewer(second);
    assert_eq!(stale.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&stale.stderr).contains("stale_snapshot"));
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_reads_filters_and_limits() {
    use serde_json::json;
    let f = Hosted::new(|db| {
        db.batch_execute(
            r"INSERT INTO tasks SELECT project_id,i,CASE i WHEN 1 THEN 'tItLe' WHEN 2 THEN 'a' WHEN 3 THEN 'B' WHEN 4 THEN 'A' ELSE 'other' END,
           CASE i WHEN 1 THEN decode('6100','hex')||convert_to('bOdY Świt %_\','utf8')
             WHEN 2 THEN 'ABC'::bytea ELSE convert_to(repeat('x',1000000),'utf8') END,
           CASE i WHEN 1 THEN 'done' WHEN 2 THEN 'blocked' ELSE 'todo' END,
           1,8-i,i,CASE i WHEN 2 THEN 'P0' ELSE 'P2' END
           FROM project,generate_series(1,7) i;
           INSERT INTO task_labels SELECT project_id,3,'match' FROM project;
           UPDATE project SET next_task_number=8;",
        )
        .unwrap();
    });
    let ids = |page: serde_json::Value| {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    let viewer_ids = |request| ids(ok(f.viewer(request))["data"].take());
    for term in ["TiTlE", "BODY", "Świt", "%", "_", r"\"] {
        assert_eq!(
            viewer_ids(json!({"scope":"all","query":term})),
            [1],
            "{term}"
        );
    }
    for term in ["świt", "missing"] {
        assert!(
            viewer_ids(json!({"scope":"all","query":term})).is_empty(),
            "{term}"
        );
    }
    assert_eq!(viewer_ids(json!({"statuses":["blocked"]})), [2]);
    assert_eq!(viewer_ids(json!({"priorities":["P2"],"limit":2})), [3, 4]);
    assert_eq!(
        viewer_ids(json!({"scope":"all","sort":"status","direction":"desc","limit":3})),
        [1, 2, 3]
    );
    assert_eq!(viewer_ids(json!({"sort":"created","limit":2})), [7, 6]);
    assert_eq!(viewer_ids(json!({"sort":"updated","limit":2})), [2, 3]);
    assert_eq!(ids(f.exec(&["list", "--open"])), [2, 3, 4, 5, 6, 7]);
    assert_eq!(ids(f.exec(&["list", "--status", "done"])), [1]);
    assert_eq!(ids(f.exec(&["list", "--label", "Match"])), [3]);
    assert_eq!(
        viewer_ids(json!({"sort":"title","limit":3})),
        [4, 2, 3],
        "fold ASCII first, then compare the original title"
    );
    let too_large = f.call(&["show", "3", "4", "5", "6", "7"]);
    assert_eq!(too_large.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&too_large.stderr).contains("response_limit"));
    let smaller = f.exec(&["show", "3", "4"]);
    assert_eq!(ids(smaller.clone()), [3, 4]);
    assert_eq!(smaller["items"][1]["body"].as_str().unwrap().len(), 1000000);
    f.assert_no_project_files();
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_reads_literal_pages_preserve_bytes_and_project_boundaries() {
    use serde_json::json;
    let f = Hosted::new(|db| {
        for (project, id, title, body) in [
            (FIRST, 1i64, "z", "a\0Żółć %_\\000 FoO"),
            (FIRST, 2, "A", "AŻółć %_\\000 foo"),
            (FIRST, 3, "FOO 東京", "unrelated"),
            (SECOND, 1, "other FOO", "a\0Żółć %_\\000 foo"),
        ] {
            db.execute(
                "INSERT INTO tasks VALUES ($1,$2,$3,$4,'todo',1,1,1,'P2')",
                &[&project, &id, &title, &body.as_bytes()],
            )
            .unwrap();
        }
    });
    let page = |request| ok(f.viewer(request))["data"].take();
    let ids = |page: &serde_json::Value| {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    for (needle, expected) in [
        ("A\0Ż", &[1][..]),
        ("\0", &[1]),
        ("żółć", &[]),
        ("Ż", &[1, 2]),
        ("東京", &[3]),
        (r"\000", &[1, 2]),
        ("%_", &[1, 2]),
        ("AŻ", &[2]),
        ("fOo", &[1, 2, 3]),
        ("xyz", &[]),
    ] {
        let result = page(json!({"query":needle,"sort":"id"}));
        assert_eq!(result["total_count"], expected.len(), "{needle:?}");
        assert_eq!(ids(&result), expected, "viewer {needle:?}");
        let search = send(f.query(json!({"operation":"search","text":needle})), 200);
        assert_eq!(
            ids(&search["output"]["data"]),
            expected,
            "search {needle:?}"
        );
    }
    let first = page(json!({"query":"fOo","sort":"title","limit":1}));
    assert_eq!(first["total_count"], 3);
    assert_eq!(first["items"][0]["id"], 2);
    let next = page(
        json!({"query":"fOo","sort":"title","limit":1,"offset":1,"snapshot":first["snapshot"]}),
    );
    assert_eq!(next["total_count"], 3);
    assert_eq!(next["items"][0]["id"], 3);
    let beyond = page(json!({"query":"fOo","sort":"title","offset":10}));
    assert_eq!(beyond["total_count"], 3);
    assert_eq!(beyond["items"], json!([]));
    let literal = f.exec(&["search", r"%_\000 FOO"]);
    assert_eq!(ids(&literal), [1, 2]);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_reads_titles_resolve_distinct_published_references() {
    use serde_json::json;
    let f = Hosted::new(|db| {
        db.batch_execute(
            "INSERT INTO project VALUES ('40000000-0000-4000-8000-000000000003','',1,2,'HID'),
                                      ('40000000-0000-4000-8000-000000000004','',1,2,'CAT');
             INSERT INTO projects SELECT project_id,'Visible' FROM project WHERE project_key='CAT';
             INSERT INTO tasks SELECT project_id,1,project_key,'','todo',1,1,1,'P2' FROM project",
        )
        .unwrap();
    });
    let query = |refs: serde_json::Value| f.query(json!({"operation":"titles","references":refs}));
    assert_eq!(
        send(
            query(json!([
                "BET-9", "CAT-002", "bet-1", "t-01", "HID-1", "1", "ALP-1", "BET-1", "ZZZ-1"
            ])),
            200
        ),
        json!({"known_keys":["BET","CAT"],"titles":[
            {"id":1,"key":null,"title":"ALP"},
            {"id":1,"key":"BET","title":"BET"}
        ]})
    );
    assert_eq!(
        send(query(json!(vec!["BET-1"; 500])), 200)["titles"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    send(query(json!(vec!["BET-1"; 501])), 400);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_reads_blocked_search_does_not_hold_the_writer_or_mix_versions() {
    use http::Method;
    use serde_json::json;
    use std::time::{Duration, Instant};
    let mut f = Hosted::new(|_| {});
    let path = format!("/v1/projects/{FIRST}/tasks");
    send(
        f.mutation(
            Method::POST,
            &path,
            &json!({"title":"match","body":"body","status":"todo"}),
            Uuid::new_v4(),
        ),
        200,
    );
    let read = || f.query(json!({"operation":"search","text":"match","ranked":true}));
    let search = read();
    let after = read();
    let edit = f.mutation(
        Method::PATCH,
        &format!("{path}/1"),
        &json!({"task_ref":"1","expect_version":1,"changes":{"status":"in-progress"}}),
        Uuid::new_v4(),
    );
    // Delay the second read statement, after the project snapshot was taken.
    // The edit leaves the indexed title and body alone.
    f.schema
        .0
        .batch_execute("BEGIN; LOCK TABLE task_search IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    let slow = std::thread::spawn(move || send(search, 200));
    let deadline = Instant::now() + Duration::from_secs(10);
    while f.scalar("SELECT count(*) FROM pg_locks WHERE relation='task_search'::regclass
                    AND database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND NOT granted")==0 {
        assert!(Instant::now()<deadline,"no blocked reader");
        std::thread::sleep(Duration::from_millis(10));
    }
    let (notify, done) = std::sync::mpsc::channel();
    let writer = std::thread::spawn(move || {
        let reply = send(edit, 200);
        notify.send(()).unwrap();
        reply
    });
    let completed = done.recv_timeout(Duration::from_secs(4));
    f.schema.0.batch_execute("COMMIT").unwrap();
    let previous = slow.join().unwrap();
    let updated = writer.join().unwrap();
    completed.expect("writer waited for a blocked search");
    assert_eq!(updated["output"]["data"]["version"], 2);
    let row = &previous["output"]["data"]["items"][0];
    assert_eq!(row["status"], "todo");
    assert_eq!(row["version"], 1);
    let next = send(after, 200);
    let row = &next["output"]["data"]["items"][0];
    assert_eq!(row["version"], 2);
    assert_eq!(row["status"], "in-progress");
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_download_reuses_its_reader_without_reserving_it() {
    use http::Method;
    use serde_json::json;
    use std::time::{Duration, Instant};

    fn blocked(tx: &mut postgres::Transaction<'_>, table: &str, count: usize) -> i32 {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let rows = tx
                .query(
                    "SELECT pid FROM pg_locks WHERE relation=$1::text::regclass AND NOT granted
                     AND database=(SELECT oid FROM pg_database WHERE datname=current_database())",
                    &[&table],
                )
                .unwrap();
            if rows.len() == count {
                return rows[0].get(0);
            }
            assert!(
                Instant::now() < deadline,
                "expected {count} blocked on {table}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    let mut f = Hosted::new(|db| {
        db.batch_execute("INSERT INTO tasks SELECT project_id,1,'match','body','todo',1,1,1,'P2' FROM project;
            INSERT INTO events SELECT project_id,id,id,'task','create',1,1,'{}',NULL FROM tasks;
            INSERT INTO attachment_blobs SELECT project_id,1,encode(sha256('abc'),'hex'),3,'raw',55,1,
              'TASKATT1'::bytea||decode('010000000300000000000000','hex')||sha256('abc')||'abc'::bytea FROM project;
            INSERT INTO task_attachments SELECT project_id,1,1,1,'abc.txt','text','text/plain',1,1,NULL,NULL FROM project;").unwrap();
    });
    let path = format!("/v1/projects/{FIRST}/tasks/1/attachments/1");
    let signer = f.signer();
    let address = f._backend.address;
    let http = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    let download = || {
        let headers = signer
            .sign_now(&Method::GET, &path.parse().unwrap(), b"", None)
            .unwrap();
        let reply = http
            .get(format!("http://{address}{path}"))
            .headers(headers)
            .send()
            .unwrap();
        assert_eq!(reply.status(), 200);
        assert!(reply.bytes().unwrap().ends_with(b"abc"));
    };
    let search = f.query(json!({"operation":"search","text":"match","ranked":true}));
    let list = || f.query(json!({"operation":"list","limit":1}));
    let (between, later, during) = (list(), list(), list());
    let history = f.query(json!({"operation":"history","id":"1","limit":100}));
    std::thread::scope(|scope| {
        // Release the ordinary reader last. A pure LIFO pool would pick it next.
        let mut tx = f.schema.0.transaction().unwrap();
        tx.batch_execute(
            "LOCK task_search IN ACCESS EXCLUSIVE MODE;
            SAVEPOINT held; LOCK attachment_blobs IN ACCESS EXCLUSIVE MODE",
        )
        .unwrap();
        let search = scope.spawn(|| send(search, 200));
        blocked(&mut tx, "task_search", 1);
        let first = scope.spawn(download);
        let pid = blocked(&mut tx, "attachment_blobs", 1);
        tx.batch_execute("ROLLBACK TO held").unwrap();
        first.join().unwrap();
        assert_eq!(send(between, 200)["output"]["data"]["items"][0]["id"], 1);
        let readers: i64 = tx
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE usename=current_user
             AND datname=current_database() AND application_name='tasks-reader'",
                &[],
            )
            .unwrap()
            .get(0);
        assert_eq!(
            readers, 2,
            "ordinary reads should reuse the download reader"
        );
        tx.commit().unwrap();
        search.join().unwrap();

        // The same backend can reuse large allocations when comparing
        // history. Return another reader last again before the next download.
        let mut tx = f.schema.0.transaction().unwrap();
        tx.batch_execute(
            "LOCK dependencies IN ACCESS EXCLUSIVE MODE;
             SAVEPOINT held; LOCK events IN ACCESS EXCLUSIVE MODE",
        )
        .unwrap();
        let page = scope.spawn(|| send(history, 200));
        let compared = blocked(&mut tx, "events", 1);
        let ordinary = scope.spawn(|| send(later, 200));
        blocked(&mut tx, "dependencies", 1);
        tx.batch_execute("ROLLBACK TO held").unwrap();
        assert_eq!(
            page.join().unwrap()["output"]["data"]["items"][0]["event_id"],
            1
        );
        tx.commit().unwrap();
        assert_eq!(
            ordinary.join().unwrap()["output"]["data"]["items"][0]["id"],
            1
        );
        assert_eq!(compared, pid, "history missed the idle download reader");

        let mut tx = f.schema.0.transaction().unwrap();
        tx.batch_execute("LOCK attachment_blobs IN ACCESS EXCLUSIVE MODE")
            .unwrap();
        let second = scope.spawn(download);
        let reused = blocked(&mut tx, "attachment_blobs", 1);
        let third = scope.spawn(download);
        blocked(&mut tx, "attachment_blobs", 2);
        assert_eq!(send(during, 200)["output"]["data"]["items"][0]["id"], 1);
        tx.commit().unwrap();
        second.join().unwrap();
        third.join().unwrap();
        assert_eq!(reused, pid, "discarded the idle download reader");
    });
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_lost_reader_fails_one_request_and_returns_capacity() {
    use serde_json::json;
    let mut f = Hosted::new(|_| {});
    let body = f.root.path().join("body.md");
    std::fs::write(&body, "body").unwrap();
    f.exec(&[
        "create",
        "--title",
        "original",
        "--body-file",
        body.to_str().unwrap(),
    ]);
    f.exec(&["update", "1", "--expect-version", "1", "--title", "second"]);
    // Break only the reader that runs our disposable schema's history query.
    // Repeat beyond the slot count so leaking even one slot per error is observable.
    f.schema
        .0
        .batch_execute(
            "CREATE OR REPLACE FUNCTION task_history_changes(prior_text text, current_text text)
         RETURNS text[] LANGUAGE plpgsql STRICT AS $$
         BEGIN
           IF current_setting('application_name') = 'tasks-reader' THEN
             PERFORM pg_terminate_backend(pg_backend_pid());
           END IF;
           RETURN ARRAY[]::text[];
         END $$",
        )
        .unwrap();
    for _ in 0..4 {
        let error = send(f.query(json!({"operation":"history","id":"1"})), 500);
        assert_eq!(error["error"]["code"], "storage");
    }
    assert_eq!(
        f.exec(&["update", "1", "--expect-version", "2", "--title", "third"])["version"],
        3
    );
    assert_eq!(f.exec(&["show", "1"])["title"], "third");
    assert_eq!(f.scalar("SELECT count(*) FROM events"), 3);
    assert_eq!(f.scalar("SELECT count(*) FROM mutation_receipts"), 3);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_idle_reader_is_replaced_before_the_next_request() {
    use serde_json::json;
    use std::time::{Duration, Instant};
    let mut f = Hosted::new(|db| {
        // Expire only the connection that reads this fixture's history.
        db.batch_execute(
            "CREATE OR REPLACE FUNCTION task_history_changes(prior_text text, current_text text)
             RETURNS text[] LANGUAGE plpgsql STRICT AS $$
             BEGIN
               PERFORM set_config('idle_session_timeout','1500ms',false);
               RETURN ARRAY['title']::text[];
             END $$",
        )
        .unwrap();
    });
    let body = f.root.path().join("body.md");
    std::fs::write(&body, "body").unwrap();
    f.exec(&[
        "create",
        "--title",
        "original",
        "--body-file",
        body.to_str().unwrap(),
    ]);
    f.exec(&["update", "1", "--expect-version", "1", "--title", "second"]);
    assert_eq!(
        f.exec(&["history", "1"])["items"][1]["changed_fields"],
        json!(["title"])
    );
    let readers = "SELECT count(*) FROM pg_stat_activity WHERE usename=current_user
        AND datname=current_database() AND application_name='tasks-reader'";
    let deadline = Instant::now() + Duration::from_secs(10);
    while f.scalar(readers) != 0 {
        assert!(Instant::now() < deadline, "reader did not expire");
        std::thread::sleep(Duration::from_millis(50));
    }
    let response = send(f.query(json!({"operation":"list","open":true})), 200);
    assert_eq!(response["output"]["data"]["items"][0]["title"], "second");
    assert_eq!(f.scalar(readers), 1);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_history_upgrade_and_sql_comparison() {
    let temp = support::temp::TempDir::new();
    let mut schema = Schema::new(temp.path());
    // Simulate the last version without the comparison helper.
    schema
        .0
        .batch_execute(
            "DROP FUNCTION IF EXISTS task_history_changes(text,text);
         UPDATE tasks_schema SET version=4",
        )
        .unwrap();
    authority::migrate(&schema.2).unwrap();
    let exists = "SELECT to_regprocedure('task_history_changes(text,text)') IS NOT NULL";
    assert!(
        schema.0.query_one(exists, &[]).unwrap().get::<_, bool>(0),
        "migration did not install the compact history comparison"
    );
    let mut diff = |a: &str, b: &str| {
        schema
            .0
            .query_one("SELECT task_history_changes($1,$2)", &[&a, &b])
            .unwrap()
            .get::<_, Option<Vec<String>>>(0)
    };
    let before = r#"{"version":1,"title":"Title","body":"A","priority":null,"labels":[],"deps":[2],"attachments":[{"id":1,"size":4}]}"#;
    let after = r#"{"version":2,"title":"New","body":"B","priority":"P2","status":"done","labels":["a"],"deps":[],"attachments":[{"size":4,"id":1}]}"#;
    assert_eq!(
        diff(before, after).unwrap(),
        ["title", "body", "labels", "deps"]
    );
    assert_eq!(diff(after, after).unwrap(), Vec::<String>::new());
    for raw in ["legacy", "null", "[]", r#"{"body":"a\u0000b"}"#] {
        assert_eq!(diff(raw, after), None);
        assert_eq!(diff(before, raw), None);
    }
    schema
        .0
        .batch_execute("DROP FUNCTION task_history_changes(text,text)")
        .unwrap();
    assert!(
        authority::open(&schema.2).is_err(),
        "partial restore must fail closed"
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_reads_history_does_not_block_admission_or_lose_the_predecessor() {
    use serde_json::json;
    use std::time::{Duration, Instant};
    let mut f = Hosted::new(|db| {
        db.execute(
            "INSERT INTO tasks VALUES ($1,1,'task','body','todo',4,1,1,'P2')",
            &[&FIRST],
        )
        .unwrap();
        for (i, snapshot) in [
            "legacy text",
            r#"{"title":"t","body":"a\u0000b","status":"todo"}"#,
            r#"{"title":"changed","body":"a\u0000c","status":"todo","labels":["new"]}"#,
            r#"{"title":"changed","body":"a\u0000c","status":"done","labels":["new"]}"#,
        ]
        .iter()
        .enumerate()
        {
            db.execute(
                "INSERT INTO events VALUES ($1,$2,1,'task','update',$2,1,$3,NULL)",
                &[&FIRST, &((i + 1) as i64), snapshot],
            )
            .unwrap();
        }
    });
    let history = f.query(json!({"operation":"history","id":"ALP-001","limit":3}));
    let list = f.query(json!({"operation":"list"}));
    f.schema
        .0
        .batch_execute("BEGIN; LOCK TABLE events IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    let slow = std::thread::spawn(move || send(history, 200));
    let deadline = Instant::now() + Duration::from_secs(10);
    while f.scalar("SELECT count(*) FROM pg_locks WHERE relation='events'::regclass
                    AND database=(SELECT oid FROM pg_database WHERE datname=current_database()) AND NOT granted")==0 {
        assert!(Instant::now()<deadline,"no blocked history reader");
        std::thread::sleep(Duration::from_millis(10));
    }
    let (notify, done) = std::sync::mpsc::channel();
    let fast = std::thread::spawn(move || {
        let reply = send(list, 200);
        notify.send(()).unwrap();
        reply
    });
    let completed = done.recv_timeout(Duration::from_secs(4));
    f.schema.0.batch_execute("COMMIT").unwrap();
    let page = slow.join().unwrap()["output"]["data"].take();
    let listed = fast.join().unwrap();
    completed.expect("admission waited for a blocked history query");
    assert_eq!(listed["output"]["data"]["items"][0]["title"], "task");
    assert_eq!(page["has_more"], true);
    assert_eq!(page["next_after"], 3);
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert!(items.iter().all(|i| i.get("snapshot").is_none()));
    assert!(items[0].get("changed_fields").is_none());
    assert!(items[1].get("changed_fields").is_none());
    assert_eq!(items[2]["changed_fields"], json!(["title", "body"]));
    let next = f.exec(&["history", "1", "--after", "3"]);
    assert_eq!(next["has_more"], false);
    assert_eq!(next["items"][0]["changed_fields"], json!(["status"]));
    let selected = f.exec(&["history", "1", "--event", "3"]);
    assert_eq!(selected["items"][0]["snapshot"]["body"], "a\0c");
    assert_eq!(
        selected["items"][0]["changed_fields"],
        items[2]["changed_fields"]
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_reads_upgrade_from_v1() {
    let tmp = support::temp::TempDir::new();
    let (mut schema, cfg) = test_schema(tmp.path());
    schema
        .0
        .batch_execute(include_str!("../src/server/postgres.sql"))
        .unwrap();
    schema.0.batch_execute("INSERT INTO server_identity VALUES (1,'10000000-0000-4000-8000-000000000001');
       CREATE TABLE tasks_schema(singleton boolean PRIMARY KEY CHECK(singleton), version integer NOT NULL);
       INSERT INTO tasks_schema VALUES(true,1);
       INSERT INTO project VALUES ('40000000-0000-4000-8000-000000000001','',1,2,'OLD');
       INSERT INTO tasks SELECT project_id,1,'original','retained','todo',1,1,1,'P2' FROM project;").unwrap();
    authority::migrate(&cfg).unwrap();
    let row=schema.0.query_one("SELECT convert_from(body,'UTF8'), (SELECT count(*) FROM pg_index
       WHERE indisvalid AND indexrelid IN ('task_priority_page'::regclass,'task_status_page'::regclass,
         'dependency_children'::regclass,'label_tasks'::regclass,'attachment_page'::regclass))
       FROM tasks WHERE id=1",&[]).unwrap();
    assert_eq!(row.get::<_, String>(0), "retained");
    assert_eq!(row.get::<_, i64>(1), 5);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_search() {
    use serde_json::json;
    let mut f = Hosted::new(|db| {
        db.batch_execute(r"INSERT INTO tasks SELECT project_id,i,
              CASE i WHEN 2 THEN 'Cache Latency' WHEN 3 THEN 'Cache Latency' WHEN 4 THEN 'Cache' ELSE 'Other' END,
              CASE i WHEN 1 THEN convert_to('cache latency','utf8')
                WHEN 5 THEN decode('6100','hex')||convert_to('Źródło %_\000 EndToken','utf8')
                WHEN 6 THEN convert_to('HeadTerm '||(SELECT string_agg('w'||x,' ') FROM generate_series(1,120000) x)||' TailTerm','utf8')
                WHEN 7 THEN convert_to(repeat('z',1048569)||' marker','utf8') ELSE 'ordinary'::bytea END,
              CASE i WHEN 3 THEN 'done' ELSE 'todo' END,1,i,i,'P2'
              FROM project,generate_series(1,7) i;
            UPDATE project SET next_task_number=8;
            INSERT INTO task_labels SELECT project_id,i,'performance' FROM project,generate_series(1,2) i;
            INSERT INTO events SELECT project_id,id,id,'task','create',1,1,'{}',NULL FROM tasks;").unwrap();
    });
    let ids = |args: &[&str]| {
        f.exec(args)["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    let first = f.exec(&["search", "cache latency", "--ranked", "--limit", "1"]);
    assert_eq!(first["items"][0]["id"], 2);
    assert_eq!(first["items"][0]["display_id"], "ALP-002");
    assert_eq!(first["items"][0]["labels"], json!(["performance"]));
    assert!(first["items"][0].get("body").is_none());
    assert_eq!(first["next_offset"], 1);
    assert_eq!(
        ids(&["search", "cache latency", "--ranked", "--offset", "1"]),
        [3, 1]
    );
    assert_eq!(
        ids(&[
            "search",
            "cac lat",
            "--ranked",
            "--prefix",
            "--label",
            "PERFORMANCE"
        ]),
        [2, 1]
    );
    assert!(ids(&["search", "cache | nonexisting", "--ranked"]).is_empty());
    assert!(ids(&["search", "\" OR *", "--ranked"]).is_empty());
    for term in ["%", "_", r"\000", "Źródło", "endtoken"] {
        assert_eq!(ids(&["search", term]), [5], "{term}");
    }
    assert!(ids(&["search", "źródło"]).is_empty());
    assert_eq!(ids(&["search", "źRÓdło endtoken", "--ranked"]), [5]);
    for (count, separator) in [(64, " "), (800, ".")] {
        let words = (1..=count)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(separator);
        assert_eq!(ids(&["search", &words, "--ranked"]), [6]);
        assert_eq!(ids(&["search", &words, "--ranked", "--prefix"]), [6]);
    }
    assert_eq!(ids(&["search", "Źródło endtoken", "--ranked"]), [5]);
    assert_eq!(ids(&["search", "headterm tailterm", "--ranked"]), [6]);
    assert_eq!(ids(&["search", "hea tai", "--ranked", "--prefix"]), [6]);
    assert!(ids(&["search", "headterm banana", "--ranked"]).is_empty());
    assert_eq!(ids(&["search", "marker", "--ranked"]), [7]);
    assert_eq!(
        f.exec(&["show", "7"])["body"].as_str().unwrap().len(),
        1048576
    );
    // A word outside PostgreSQL's lexeme limit cannot weaken an AND.
    assert!(ids(&["search", &format!("cache {}", "z".repeat(2047)), "--ranked"]).is_empty());
    assert_eq!(ids(&["search", &"cache ".repeat(64), "--ranked"]).len(), 4);
    assert_eq!(
        f.call(&["search", "cache", "--ranked", "--after", "1"])
            .status
            .code(),
        Some(2)
    );
    let plain = f.exec(&["search", "CACHE", "--limit", "2"]);
    assert_eq!(plain["next_after"], 2);
    assert_eq!(ids(&["search", "cache", "--after", "2"]), [3, 4]);
    assert_eq!(ids(&["search", "cache", "--label", "Performance"]), [1, 2]);
    for term in ["  ".to_owned(), "x ".repeat(65), "x".repeat(4097)] {
        assert_eq!(
            f.call(&["search", &term, "--ranked"]).status.code(),
            Some(2)
        );
    }
    f.assert_no_project_files();
    assert_eq!(
        f.call(&[
            "update",
            "2",
            "--title",
            "changedterm",
            "--expect-version",
            "99"
        ])
        .status
        .code(),
        Some(4)
    );
    assert!(ids(&["search", "changedterm", "--ranked"]).is_empty());
    f.exec(&[
        "update",
        "2",
        "--title",
        "changedterm",
        "--expect-version",
        "1",
    ]);
    assert_eq!(ids(&["search", "changedterm", "--ranked"]), [2]);
    assert_eq!(ids(&["search", "cache latency", "--ranked"]), [3, 1]);
    assert_eq!(f.schema.0.query_one("SELECT convert_from(substring(body FROM 3),'UTF8') FROM tasks WHERE project_id=$1 AND id=5",&[&FIRST]).unwrap().get::<_,String>(0),r"Źródło %_\000 EndToken");
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_search_backfill_and_rollback() {
    let temp = support::temp::TempDir::new();
    let (mut schema, cfg) = test_schema(temp.path());
    schema
        .0
        .batch_execute(include_str!("../src/server/postgres.sql"))
        .unwrap();
    schema.0.batch_execute("INSERT INTO server_identity VALUES (1,'10000000-0000-4000-8000-000000000001');
       INSERT INTO project VALUES ('40000000-0000-4000-8000-000000000001','',1,2,'OLD');
       INSERT INTO tasks SELECT project_id,1,'urgent',decode('610062','hex'),'todo',1,1,1,'P2' FROM project;").unwrap();
    let indexes = |db: &mut Client, words: &str| {
        db.query_one(
            "SELECT document @@ plainto_tsquery('simple',$1) FROM task_search WHERE task_id=1",
            &[&words],
        )
        .unwrap()
        .get::<_, bool>(0)
    };
    for _ in 0..2 {
        authority::migrate(&cfg).unwrap();
        assert_eq!(
            schema
                .0
                .query_one("SELECT search_words('ŹRÓDŁO' COLLATE \"C\")", &[])
                .unwrap()
                .get::<_, String>(0),
            "źródło"
        );
        assert!(indexes(&mut schema.0, "urgent a b"));
    }
    schema
        .0
        .batch_execute("BEGIN; UPDATE tasks SET body='replacement' WHERE id=1;")
        .unwrap();
    assert!(indexes(&mut schema.0, "replacement"));
    assert!(!indexes(&mut schema.0, "a b"));
    schema.0.batch_execute("ROLLBACK").unwrap();
    assert!(indexes(&mut schema.0, "urgent a b"));
    assert!(!indexes(&mut schema.0, "replacement"));
    schema
        .0
        .batch_execute("ALTER TABLE tasks DISABLE TRIGGER update_search")
        .unwrap();
    assert!(authority::open(&cfg).is_err());
    schema
        .0
        .batch_execute(
            "ALTER TABLE tasks ENABLE TRIGGER update_search; DROP INDEX task_search_terms",
        )
        .unwrap();
    assert!(authority::open(&cfg).is_err());
}

impl Hosted {
    fn signer(&self) -> tasks_cli::remote::signing::SigningIdentity {
        let tasks_cli::remote::config::Profile::Remote {
            server_id,
            credential_id,
            credential_file,
            ..
        } = tasks_cli::remote::config::load(&self.client).unwrap();
        tasks_cli::remote::signing::SigningIdentity {
            server_id,
            credential_id,
            key: tasks_cli::remote::credentials::load_key(&credential_file).unwrap(),
        }
    }

    fn export(&self) -> reqwest::blocking::Response {
        let signer = self.signer();
        let path = format!("/v1/projects/{FIRST}/export");
        let headers = signer
            .sign_now(&http::Method::GET, &path.parse().unwrap(), b"", None)
            .unwrap();
        reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .unwrap()
            .get(format!("http://{}{path}", self._backend.address))
            .headers(headers)
            .send()
            .unwrap()
    }
    // Send just enough of a signed request for the service to hold its slot.
    fn open_request(&self, method: http::Method, path: &str, body: &[u8]) -> std::net::TcpStream {
        use std::io::Write;
        let headers = self
            .signer()
            .sign_now(&method, &path.parse().unwrap(), body, None)
            .unwrap();
        let mut socket = std::net::TcpStream::connect(self._backend.address).unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(30)))
            .unwrap();
        let mut request=format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",body.len());
        for (k, v) in &headers {
            if k != http::header::CONTENT_LENGTH {
                request.push_str(&format!("{k}: {}\r\n", v.to_str().unwrap()));
            }
        }
        request.push_str("\r\n");
        socket.write_all(request.as_bytes()).unwrap();
        socket
    }

    fn assert_all_slots_available(&mut self) {
        use tasks_cli::server::transport::MAX_OPERATIONS;
        let admitted = |db: &mut Client| {
            db.query_one("SELECT count(*) FROM replay_nonces", &[])
                .unwrap()
                .get::<_, i64>(0)
        };
        let before = admitted(&mut self.schema.0);
        let pending = (0..MAX_OPERATIONS)
            .map(|_| {
                self.open_request(
                    http::Method::POST,
                    &format!("/v1/projects/{FIRST}/query"),
                    br#"{"op":"rules"}"#,
                )
            })
            .collect::<Vec<_>>();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while admitted(&mut self.schema.0) - before < MAX_OPERATIONS as i64 {
            assert!(std::time::Instant::now()<deadline,"all {MAX_OPERATIONS} operation slots must recover with stalled sockets still open; got {}",admitted(&mut self.schema.0)-before);
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        drop(pending);
    }

    fn readers(&mut self) -> i64 {
        self.schema.0.query_one("SELECT count(*) FROM pg_stat_activity
            WHERE datname=current_database() AND usename=current_user AND application_name='tasks-export'",&[])
            .unwrap().get(0)
    }
    fn wait_for_reader_close(&mut self) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while self.readers() != 0 {
            assert!(
                std::time::Instant::now() < until,
                "export reader still active"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_export() {
    use std::io::{BufRead, BufReader, Read};
    let mut f = Hosted::new(|db| {
        db.batch_execute("INSERT INTO tasks SELECT project_id,i,CASE i WHEN 20 THEN 'before-edit' ELSE 'Task '||i END,
           CASE i WHEN 1 THEN decode('6100620d0a','hex') ELSE convert_to(repeat('x',550000),'UTF8') END,
           CASE WHEN i=2 THEN 'done' ELSE 'todo' END,1,i,i,'P2' FROM project,generate_series(1,20) i WHERE project_key='ALP';
           UPDATE project SET next_task_number=21, rules_markdown=decode('720075','hex') WHERE project_key='ALP';
           INSERT INTO events SELECT project_id,id,id,'task','create',1,1,'{}',NULL FROM tasks;
           INSERT INTO dependencies SELECT project_id,20,1 FROM project WHERE project_key='ALP';
           INSERT INTO task_labels SELECT project_id,20,'last' FROM project WHERE project_key='ALP';
           INSERT INTO attachment_blobs SELECT project_id,1,encode(sha256('NOT-EXPORTED'),'hex'),12,'raw',64,1,
             'TASKATT1'::bytea||decode('010000000c00000000000000','hex')||sha256('NOT-EXPORTED')||'NOT-EXPORTED'::bytea
             FROM project WHERE project_key='ALP';
           INSERT INTO task_attachments SELECT project_id,1,1,1,'sample.txt','text','text/plain',1,1,NULL,NULL
             FROM project WHERE project_key='ALP';
           INSERT INTO task_attachments SELECT project_id,2,1,1,'old.txt','text','text/plain',1,1,2,2
             FROM project WHERE project_key='ALP';").unwrap();
    });
    let mut stream = BufReader::new(f.export());
    let mut start = Vec::new();
    for _ in 0..2 {
        assert!(stream.read_until(b'\n', &mut start).unwrap() > 0);
    }
    assert!(std::str::from_utf8(&start)
        .unwrap()
        .contains("\"kind\":\"chunk\""));
    assert_eq!(f.readers(), 1, "the paused export must own a live snapshot");
    f.assert_no_project_files();
    let update = f.exec(&[
        "update",
        "20",
        "--expect-version",
        "1",
        "--title",
        "after-edit",
    ]);
    assert_eq!(update["version"], 2);
    assert_eq!(f.readers(), 1);
    let mut bytes = Vec::new();
    let result = tasks_cli::remote::export::consume(
        &mut start.as_slice().chain(stream),
        &mut bytes,
        FIRST.parse().unwrap(),
    )
    .unwrap();
    assert_eq!(result.task_count, 20);
    assert_eq!(result.byte_count, bytes.len() as u64);
    assert_eq!(result.sha256, tasks_cli::markdown::sha256(&bytes));
    let markdown = String::from_utf8(bytes).unwrap();
    assert!(markdown.starts_with("# Task Backlog\n\n> Snapshot export"));
    assert!(markdown.contains("PostgreSQL"));
    assert!(markdown.contains("1 attachment(s) on 1 task(s)"));
    assert!(markdown.contains("\nr\0u\n<!-- tasks-cli:canonical-v1:end-rules "));
    assert!(markdown.contains("\na\0b\r\n<!-- tasks-cli:canonical-v1:end-body "));
    assert!(markdown.contains("- A1 sample.txt (text/plain, 12 bytes, sha256 "));
    assert!(!markdown.contains("NOT-EXPORTED"));
    assert!(!markdown.contains("old.txt"));
    assert!(markdown.contains("### ALP-020 before-edit\nStatus: todo\nVersion: 1\nDepends on: ALP-001\nLabels: last\nPriority: P2\nBody:\n"));
    assert!(!markdown.contains("after-edit"));
    assert!(
        markdown.find("### ALP-020 ").unwrap() < markdown.find("## done\n\n### ALP-002 ").unwrap()
    );
    f.wait_for_reader_close();
    let pooled = "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database()
        AND usename=current_user AND application_name IN ('tasks-reader','tasks-export')";
    assert_eq!(
        f.scalar(pooled),
        1,
        "a completed export should return one reader"
    );
    let mut held = [f.export(), f.export()];
    for paused in &mut held {
        paused.read_exact(&mut [0u8; 1000]).unwrap();
    }
    assert_eq!(f.readers(), 2);
    assert_eq!(f.export().status(), http::StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(f.exec(&["show", "20"])["version"], 2);
    assert_eq!(
        f.scalar(pooled),
        3,
        "two exports leave a slot for interactive reads"
    );
    drop(held);
    f.wait_for_reader_close();
    for _ in 0..3 {
        let mut cancelled = f.export();
        cancelled.read_exact(&mut [0u8; 1000]).unwrap();
        assert_eq!(f.readers(), 1);
        drop(cancelled);
        f.wait_for_reader_close();
    }
    assert_eq!(f.exec(&["show", "20"])["title"], "after-edit");
    assert_eq!(
        f.scalar(&format!("{pooled} AND state='idle' AND xact_start IS NULL")),
        3,
        "reuse the sessions without retaining snapshots or locks"
    );

    // A client keeps TCP open without draining the response. Waiting for
    // the sender's queue alone cannot release bytes held by a blocked socket.
    let path = format!("/v1/projects/{FIRST}/export");
    let stalled = (0..2)
        .map(|_| {
            let mut socket = BufReader::new(f.open_request(http::Method::GET, &path, b""));
            let mut line = String::new();
            socket.read_line(&mut line).unwrap();
            assert!(line.starts_with("HTTP/1.1 200"), "{line}");
            socket.read_exact(&mut [0u8; 1000]).unwrap();
            socket
        })
        .collect::<Vec<_>>();
    assert_eq!(f.readers(), 2);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(35);
    while f.readers() != 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "stalled reader never expired"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    f.assert_all_slots_available();
    drop(stalled);
}

impl Hosted {
    fn signed(
        &self,
        method: http::Method,
        path: &str,
        body: Vec<u8>,
        id: Uuid,
        kind: &str,
    ) -> reqwest::blocking::RequestBuilder {
        let headers = self
            .signer()
            .sign_now_with_content_type(&method, &path.parse().unwrap(), &body, Some(id), kind)
            .unwrap();
        reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .unwrap()
            .request(method, format!("http://{}{path}", self._backend.address))
            .headers(headers)
            .body(body)
    }

    fn mutation(
        &self,
        method: http::Method,
        path: &str,
        body: &serde_json::Value,
        id: Uuid,
    ) -> reqwest::blocking::RequestBuilder {
        self.signed(
            method,
            path,
            serde_json::to_vec(body).unwrap(),
            id,
            "application/json",
        )
    }

    fn scalar(&mut self, sql: &str) -> i64 {
        self.schema.0.query_one(sql, &[]).unwrap().get(0)
    }
}

#[track_caller]
fn send(request: reqwest::blocking::RequestBuilder, status: u16) -> serde_json::Value {
    let reply = request.send().unwrap();
    let code = reply.status().as_u16();
    let bytes = reply.bytes().unwrap();
    assert_eq!(code, status, "{}", String::from_utf8_lossy(&bytes));
    serde_json::from_slice(&bytes).unwrap()
}

fn race(requests: [reqwest::blocking::RequestBuilder; 2]) -> [reqwest::blocking::Response; 2] {
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    requests
        .map(|request| {
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                request.send().unwrap()
            })
        })
        .map(|worker| worker.join().unwrap())
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_writes() {
    use http::Method;
    use serde_json::json;
    let mut f = Hosted::new(|_| {});
    let path = format!("/v1/projects/{FIRST}/tasks");
    let create = json!({"title":"first","body":"a\0b","status":"to-verify","labels":["FOO","foo"]});
    let id = Uuid::new_v4();
    // Discard the first successful response, as on a lost acknowledgement.
    assert_eq!(
        f.mutation(Method::POST, &path, &create, id)
            .send()
            .unwrap()
            .status(),
        200
    );
    let replay = send(f.mutation(Method::POST, &path, &create, id), 200);
    assert_eq!(replay["receipt"]["request_id"], id.to_string());
    assert_eq!(replay["output"]["data"]["id"], 1);
    assert_eq!(replay["output"]["data"]["event_id"], 1);
    let conflict = send(
        f.mutation(Method::POST, &path, &json!({"title":"other","body":""}), id),
        409,
    );
    assert_eq!(conflict["error"]["code"], "idempotency_conflict");
    assert!(conflict.get("receipt").is_none());
    assert_eq!(f.scalar("SELECT count(*) FROM events"), 1);
    assert_eq!(f.scalar("SELECT count(*) FROM mutation_receipts"), 1);
    let second = send(
        f.mutation(
            Method::POST,
            &path,
            &json!({"title":"second","body":"","deps":["ALP-001"]}),
            Uuid::new_v4(),
        ),
        200,
    );
    assert_eq!(second["output"]["data"]["id"], 2);
    let first_path = format!("{path}/1");
    let cycle =
        json!({"task_ref":"ALP-001","expect_version":1,"changes":{"title":"not saved","deps":[2]}});
    let rejected = Uuid::new_v4();
    let refusal = send(
        f.mutation(Method::PATCH, &first_path, &cycle, rejected),
        400,
    );
    assert!(refusal["error"]["message"]
        .as_str()
        .unwrap()
        .contains("cycle"));
    assert_eq!(f.exec(&["show", "1"])["body"], "a\0b");
    let blocked = send(
        f.mutation(
            Method::PATCH,
            &format!("{path}/2"),
            &json!({"task_ref":"2","expect_version":1,
        "changes":{"status":"done"}}),
            Uuid::new_v4(),
        ),
        400,
    );
    assert!(blocked["error"]["message"]
        .as_str()
        .unwrap()
        .contains("to-verify"));
    let update = json!({"task_ref":"1","expect_version":1,"changes":{"title":"changed","add_labels":["bar"],"status":"done"}});
    let edit = Uuid::new_v4();
    let applied = send(f.mutation(Method::PATCH, &first_path, &update, edit), 200);
    assert_eq!(
        applied["output"]["data"]["task_state"]["has_dependents"],
        true
    );
    assert_eq!(
        applied["output"]["data"]["task_state"]["detail"]["labels"],
        json!(["bar", "foo"])
    );
    assert_eq!(
        send(f.mutation(Method::PATCH, &first_path, &update, edit), 200),
        applied
    );
    assert_eq!(
        send(
            f.mutation(Method::PATCH, &first_path, &cycle, rejected),
            400
        ),
        refusal
    );
    let stale = Uuid::new_v4();
    let stale_reply = send(f.mutation(Method::PATCH, &first_path, &update, stale), 409);
    assert_eq!(stale_reply["receipt"]["status"], 409);
    assert_eq!(
        send(f.mutation(Method::PATCH, &first_path, &update, stale), 409),
        stale_reply
    );
    let viewer = format!("/v1/projects/{FIRST}/viewer/update");
    let no_change = send(
        f.mutation(
            Method::PATCH,
            &viewer,
            &json!({"request":{"id":1,"expect_version":2,
        "changes":{"title":"changed"}}}),
            Uuid::new_v4(),
        ),
        200,
    );
    assert_eq!(no_change["output"]["data"]["version"], 2);
    assert!(no_change["output"]["data"]["event_id"].is_null());
    let saved = send(
        f.mutation(
            Method::PATCH,
            &viewer,
            &json!({"request":{"id":2,"expect_version":1,
        "changes":{"status":"done","priority":"P1"}}}),
            Uuid::new_v4(),
        ),
        200,
    );
    assert_eq!(
        saved["output"]["data"]["task_state"]["row"]["priority"],
        "P1"
    );
    assert_eq!(f.scalar("SELECT count(*) FROM events"), 4);
    assert_eq!(f.scalar("SELECT count(*) FROM dependencies"), 1);
    assert_eq!(
        f.scalar(
            "SELECT count(*) FROM events WHERE attribution_json::json->>'actor_id' IS NOT NULL"
        ),
        4
    );
    assert_eq!(f.exec(&["show", "1"])["title"], "changed");
    let simultaneous = race(["third", "fourth"].map(|title| {
        f.mutation(
            Method::POST,
            &path,
            &json!({"title":title,"body":""}),
            Uuid::new_v4(),
        )
    }));
    let mut numbers = simultaneous.map(|r| {
        assert_eq!(r.status(), 200);
        let value: serde_json::Value = serde_json::from_slice(&r.bytes().unwrap()).unwrap();
        value["output"]["data"]["id"].as_u64().unwrap()
    });
    numbers.sort();
    assert_eq!(numbers, [3, 4]);
    let mut codes = race(["winner A", "winner B"].map(|title| {
        f.mutation(
            Method::PATCH,
            &first_path,
            &json!({"task_ref":"1","expect_version":2,"changes":{"title":title}}),
            Uuid::new_v4(),
        )
    }))
    .map(|r| r.status().as_u16());
    codes.sort();
    assert_eq!(codes, [200, 409]);
    assert_eq!(f.scalar("SELECT count(*) FROM events"), 7);
    assert_eq!(f.scalar("SELECT count(*) FROM tasks"), 4);
    f.assert_no_project_files();
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_writes_project() {
    use http::Method;
    use serde_json::json;
    let mut f = Hosted::new(|_| {});
    let project = Uuid::new_v4();
    let route = format!("/v1/projects/{project}");
    let missing = Uuid::new_v4();
    let task = json!({"title":"never apply","body":""});
    let refusal = send(
        f.mutation(Method::POST, &format!("{route}/tasks"), &task, missing),
        404,
    );
    assert_eq!(refusal["receipt"]["status"], 404);
    // Owning a refusal does not make a project visible to *any* read route.
    let project_id = project.to_string();
    for command in [&["rules", "show"][..], &["project-key"][..], &["list"][..]] {
        let mut args = vec!["--project", project_id.as_str()];
        args.extend_from_slice(command);
        let output = run(&f.client, &args);
        assert_eq!(
            output.status.code(),
            Some(3),
            "{command:?} {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    let create = json!({"project_id":project,"project_key":"NEW","name":"New project"});
    let conflict = json!({"project_id":project,"project_key":"ALP","name":"New project"});
    let denied = Uuid::new_v4();
    let duplicate = send(
        f.mutation(Method::POST, "/v1/projects", &conflict, denied),
        409,
    );
    assert_eq!(f.scalar("SELECT count(*) FROM projects"), 2);
    assert_eq!(f.scalar("SELECT count(*) FROM metadata_events"), 0);
    let request_id = Uuid::new_v4();
    let created = send(
        f.mutation(Method::POST, "/v1/projects", &create, request_id),
        200,
    );
    assert_eq!(created["output"]["data"]["project_id"], project.to_string());
    assert_eq!(
        send(
            f.mutation(Method::POST, "/v1/projects", &create, request_id),
            200
        ),
        created
    );
    assert_eq!(
        send(
            f.mutation(Method::POST, &format!("{route}/tasks"), &task, missing),
            404
        ),
        refusal
    );
    assert_eq!(
        send(
            f.mutation(Method::POST, "/v1/projects", &conflict, denied),
            409
        ),
        duplicate
    );
    send(
        f.mutation(Method::POST, "/v1/projects", &create, Uuid::new_v4()),
        409,
    );
    assert_eq!(f.scalar("SELECT count(*) FROM projects"), 3);
    assert_eq!(f.scalar("SELECT count(*) FROM tasks"), 0);
    let put = |path: &str, data: serde_json::Value, code| {
        send(
            f.mutation(
                Method::PUT,
                &format!("{route}/{path}"),
                &data,
                Uuid::new_v4(),
            ),
            code,
        )
    };
    put("key", json!({"project_key":"ALP"}), 409);
    for _ in 0..2 {
        let v = put("key", json!({"project_key":"FOO"}), 200);
        assert_eq!(v["output"]["data"]["project_key"], "FOO");
    }
    for version in [1, 2] {
        let v = put(
            "rules",
            json!({"body":"a\0b","expect_version":version}),
            200,
        );
        assert_eq!(v["output"]["data"]["version"], 2);
    }
    put("rules", json!({"body":"discarded","expect_version":1}), 409);
    let archived = put("archive", json!({"archived":true}), 200);
    let again = put("archive", json!({"archived":true}), 200);
    assert!(archived["output"]["data"]["archived_at_ms"].is_number());
    assert_eq!(archived["output"], again["output"]);
    assert_eq!(f.scalar("SELECT count(*) FROM metadata_events"), 3);
    assert_eq!(
        f.scalar("SELECT count(*) FROM directory WHERE archived AND project_key='FOO'"),
        1
    );
    assert_eq!(f.scalar("SELECT count(*) FROM project WHERE project_key='FOO' AND rules_version=2 AND rules_markdown=decode('610062','hex')"),1);
    assert_eq!(
        f.scalar("SELECT count(*) FROM events WHERE entity_type='rules' AND operation='set'"),
        1
    );
    for _ in 0..2 {
        let reply = send(
            f.mutation(
                Method::PUT,
                &format!("{route}/archive"),
                &json!({"archived":false}),
                Uuid::new_v4(),
            ),
            200,
        );
        assert_eq!(
            reply["output"]["data"]["archived_at_ms"],
            serde_json::Value::Null
        );
        assert_eq!(f.scalar("SELECT count(*) FROM directory WHERE archived"), 0);
        assert_eq!(f.scalar("SELECT count(*) FROM metadata_events"), 4);
    }
    send(
        f.mutation(
            Method::PUT,
            &format!("{route}/archive"),
            &json!({"archived":true}),
            Uuid::new_v4(),
        ),
        200,
    );
    assert_eq!(f.scalar("SELECT count(*) FROM directory WHERE archived"), 1);
    let new = send(
        f.mutation(
            Method::POST,
            &format!("{route}/tasks"),
            &task,
            Uuid::new_v4(),
        ),
        200,
    );
    assert_eq!(new["output"]["data"]["display_id"], "FOO-001");
    assert_eq!(f.scalar("SELECT count(*) FROM directory WHERE archived"), 0);
    assert_eq!(f.scalar("SELECT count(*) FROM metadata_events WHERE attribution_json::json->>'actor_id' IS NOT NULL"),5);
    f.assert_no_project_files();
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_writes_attachments() {
    use http::Method;
    use serde_json::json;
    use tasks_cli::attachment::{
        envelope,
        frame::{upload, UploadItem, UploadMetadata},
        Limits,
    };
    let mut f = Hosted::new(|_| {});
    let path = format!("/v1/projects/{FIRST}/tasks");
    send(
        f.mutation(
            Method::POST,
            &path,
            &json!({"title":"attachment task","body":"task\0body"}),
            Uuid::new_v4(),
        ),
        200,
    );
    let path = format!("{path}/1/attachments");
    let payload = envelope::encode(&b"abc"[..], "a.txt", &Limits::PRODUCTION).unwrap();
    let batch = |count, version| {
        let items = (0..count)
            .map(|i| UploadItem {
                name: format!("item-{i}.txt"),
                original_size: payload.original_size(),
                original_sha256: payload.sha256().to_owned(),
                stored_size: payload.bytes().len() as u64,
            })
            .collect();
        upload(
            &UploadMetadata {
                format: 1,
                task_ref: "ALP-001".into(),
                expect_version: version,
                items,
                attribution: Default::default(),
            },
            &vec![payload.bytes(); count],
        )
        .unwrap()
    };
    let id = Uuid::new_v4();
    let add = |bytes, id, status| {
        send(
            f.signed(Method::POST, &path, bytes, id, "application/octet-stream"),
            status,
        )
    };
    let frame = batch(2, 1);
    let added = add(frame.clone(), id, 200);
    assert_eq!(add(frame, id, 200), added);
    assert_eq!(
        add(batch(1, 1), id, 409)["error"]["code"],
        "idempotency_conflict"
    );
    let data = &added["output"]["data"];
    assert_eq!(data["attachments"][0]["deduplicated"], false);
    assert_eq!(data["attachments"][1]["deduplicated"], true);
    assert_eq!(data["attachment_state"]["attachment_count"], 2);
    let full = add(batch(31, 2), Uuid::new_v4(), 400);
    assert_eq!(full["error"]["code"], "task_attachment_limit");
    let bad_id = Uuid::new_v4();
    let invalid = add(vec![0; 10], bad_id, 400);
    assert_eq!(invalid["receipt"]["status"], 400);
    assert_eq!(add(vec![0; 10], bad_id, 400), invalid);
    let detach = |ids: serde_json::Value, version, id, status| {
        send(
            f.mutation(
                Method::POST,
                &format!("{path}/detach"),
                &json!({"expect_version":version,"task_ref":"ALP-001","attachments":ids}),
                id,
            ),
            status,
        )
    };
    detach(json!([1, 3]), 2, Uuid::new_v4(), 404);
    let rid = Uuid::new_v4();
    let changed = detach(json!([1, 1]), 2, rid, 200);
    assert_eq!(changed["output"]["data"]["detached"], json!([1]));
    assert_eq!(
        changed["output"]["data"]["attachment_state"]["attachment_count"],
        1
    );
    assert_eq!(detach(json!([1, 1]), 2, rid, 200), changed);
    let unchanged = detach(json!([1]), 3, Uuid::new_v4(), 200);
    assert_eq!(unchanged["output"]["data"]["version"], 3);
    assert!(unchanged["output"]["data"]["event_id"].is_null());
    let last = add(batch(1, 3), Uuid::new_v4(), 200);
    assert_eq!(
        last["output"]["data"]["attachments"][0]["deduplicated"],
        true
    );
    assert_eq!(f.scalar("SELECT count(*) FROM attachment_blobs"), 1);
    let blob: Vec<u8> = f
        .schema
        .0
        .query_one("SELECT envelope FROM attachment_blobs", &[])
        .unwrap()
        .get(0);
    assert_eq!(blob, payload.bytes());
    assert_eq!(
        f.scalar("SELECT count(*) FROM task_attachments WHERE detached_event_id IS NULL"),
        2
    );
    assert_eq!(f.scalar("SELECT count(*) FROM task_attachments WHERE attachment_id=1 AND detached_event_id=3 AND added_event_id=2"),1);
    assert_eq!(f.scalar("SELECT count(*) FROM events"), 4);
    let snapshot: String = f
        .schema
        .0
        .query_one(
            "SELECT snapshot_json FROM events WHERE operation='detach'",
            &[],
        )
        .unwrap()
        .get(0);
    let snapshot: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
    assert_eq!(snapshot["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot["attachments"][0]["id"], 2);
    assert_eq!(snapshot["body"], "task\0body");
    f.assert_no_project_files();
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_writes_atomic() {
    use http::Method;
    use serde_json::json;
    let mut f = Hosted::new(|db| {
        db.batch_execute("CREATE FUNCTION fail_receipt() RETURNS trigger LANGUAGE plpgsql AS $$
          BEGIN RAISE EXCEPTION 'injected terminal storage failure'; END $$;
          CREATE TRIGGER injected BEFORE INSERT ON mutation_receipts FOR EACH ROW EXECUTE FUNCTION fail_receipt();").unwrap();
    });
    let path = format!("/v1/projects/{FIRST}/tasks");
    let task = json!({"title":"indexedword","body":"a\0b","labels":["atomic"]});
    let id = Uuid::new_v4();
    let failure = send(f.mutation(Method::POST, &path, &task, id), 500);
    assert!(failure.get("receipt").is_none());
    for sql in [
        "SELECT count(*) FROM tasks",
        "SELECT count(*) FROM task_search",
        "SELECT count(*) FROM task_labels",
        "SELECT count(*) FROM events",
        "SELECT count(*) FROM mutation_receipts",
    ] {
        assert_eq!(f.scalar(sql), 0, "{sql}");
    }
    assert_eq!(f.scalar("SELECT max(next_task_number) FROM project"), 1);
    f.schema
        .0
        .batch_execute("DROP TRIGGER injected ON mutation_receipts")
        .unwrap();
    let reply = send(f.mutation(Method::POST, &path, &task, id), 200);
    assert_eq!(reply["output"]["data"]["id"], 1);
    let invalid = json!({"title":"a\0b","body":""});
    let err = send(
        f.mutation(Method::POST, &path, &invalid, Uuid::new_v4()),
        400,
    );
    assert_eq!(err["receipt"]["status"], 400);
    for title in ["other", "third", "fourth"] {
        send(
            f.mutation(
                Method::POST,
                &path,
                &json!({"title":title,"body":""}),
                Uuid::new_v4(),
            ),
            200,
        );
    }
    let edit = |id: u64, version: u64, changes: serde_json::Value, status: u16| {
        send(
            f.mutation(
                Method::PATCH,
                &format!("{path}/{id}"),
                &json!({"task_ref":id.to_string(),"expect_version":version,"changes":changes}),
                Uuid::new_v4(),
            ),
            status,
        )
    };
    edit(2, 1, json!({"deps":[1],"status":"done"}), 400);
    edit(2, 1, json!({"deps":[1,1]}), 400);
    edit(2, 1, json!({"deps":[2]}), 400);
    edit(2, 1, json!({"deps":[7]}), 400);
    edit(2, 1, json!({"deps":[1],"clear_deps":true}), 400);
    edit(2, 1, json!({"labels":[],"add_labels":["both"]}), 400);
    let linked = edit(2, 1, json!({"deps":[3,1]}), 200);
    assert_eq!(
        linked["output"]["data"]["task_state"]["detail"]["deps"],
        json!([1, 3])
    );
    edit(4, 1, json!({"deps":[2]}), 200);
    let cycle = edit(1, 1, json!({"deps":[4]}), 400);
    assert!(cycle["error"]["message"]
        .as_str()
        .unwrap()
        .contains("cycle"));
    edit(3, 1, json!({"status":"cancelled"}), 200);
    let done = edit(2, 2, json!({"deps":[3],"status":"done"}), 200);
    assert_eq!(
        done["output"]["data"]["task_state"]["detail"]["deps"],
        json!([3])
    );
    let cleared = edit(4, 2, json!({"clear_deps":true,"status":"done"}), 200);
    assert_eq!(
        cleared["output"]["data"]["task_state"]["row"]["dependency_count"],
        0
    );
    assert_eq!(f.scalar("SELECT count(*) FROM dependencies"), 1);
    assert_eq!(f.scalar("SELECT count(*) FROM events"), 9);
    assert_eq!(f.scalar("SELECT count(*) FROM task_search"), 4);
    f.assert_no_project_files();
}

#[test]
#[cfg(feature = "test-hooks")]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_writes_detached_quota() {
    use tasks_cli::attachment::{envelope, Limits};
    let bytes = b"deduplicated content";
    let size = envelope::encode(&bytes[..], "a.txt", &Limits::PRODUCTION)
        .unwrap()
        .bytes()
        .len();
    // Only the child gets the exact project quota, never concurrent tests.
    const CHILD: &str = "TASKS_TEST_DETACHED_QUOTA_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let out = support::process::command(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "pg19_writes_detached_quota",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("TASKS_TEST_PROJECT_ATTACHMENT_QUOTA", size.to_string())
            .output()
            .unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    let mut f = Hosted::new(|_| {});
    let path = f.root.path().join("a.txt");
    let file = path.to_str().unwrap();
    std::fs::write(&path, bytes).unwrap();
    f.exec(&["create", "--title", "quota", "--body-file", file]);
    f.exec(&[
        "attachment",
        "add",
        "1",
        "--expect-version",
        "1",
        "--file",
        file,
    ]);
    f.exec(&["attachment", "detach", "1", "A1", "--expect-version", "2"]);
    assert_eq!(
        f.scalar("SELECT sum(stored_size)::bigint FROM attachment_blobs"),
        size as i64
    );
    assert_eq!(
        f.scalar("SELECT count(*) FROM task_attachments WHERE detached_event_id IS NULL"),
        0
    );
    std::fs::write(&path, b"different content").unwrap();
    let add = [
        "attachment",
        "add",
        "1",
        "--expect-version",
        "3",
        "--file",
        file,
    ];
    let denied = f.call(&add);
    assert_eq!(
        denied.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&denied.stderr)
    );
    let err: serde_json::Value = serde_json::from_slice(&denied.stderr).unwrap();
    assert_eq!(err["error"]["code"], "project_attachment_quota");
    std::fs::write(&path, bytes).unwrap();
    let hit = f.exec(&add);
    assert_eq!(hit["attachments"][0]["deduplicated"], true);
    assert_eq!(hit["version"], 4);
    assert_eq!(f.scalar("SELECT count(*) FROM attachment_blobs"), 1);
    assert_eq!(f.scalar("SELECT count(*) FROM events"), 4);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_writes_charge_each_reference_at_the_original_stored_size() {
    use http::Method;
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use tasks_cli::attachment::{
        envelope,
        frame::{upload, UploadItem, UploadMetadata},
        Limits,
    };
    let mut f = Hosted::new(|_| {});
    let path = format!("/v1/projects/{FIRST}/tasks");
    for name in ["one", "two"] {
        send(
            f.mutation(
                Method::POST,
                &path,
                &json!({"title":name,"body":""}),
                Uuid::new_v4(),
            ),
            200,
        );
    }
    let encode = |byte: u8| {
        let data = vec![byte; 2 * 1024 * 1024];
        let mut raw = b"TASKATT1\x01\x00\x00\x00".to_vec();
        raw.extend_from_slice(&(data.len() as u64).to_le_bytes());
        raw.extend_from_slice(&Sha256::digest(&data));
        raw.extend_from_slice(&data);
        let packed = envelope::encode(&data[..], "packed.txt", &Limits::PRODUCTION).unwrap();
        assert_eq!(packed.codec(), envelope::Codec::Xz);
        (raw, packed)
    };
    let add = |id: u64,
               version: u64,
               count: usize,
               item: &envelope::ValidatedEnvelope,
               bytes: &[u8],
               code: u16| {
        let items = (0..count)
            .map(|i| UploadItem {
                name: format!("file-{i}.txt"),
                original_size: item.original_size(),
                original_sha256: item.sha256().to_owned(),
                stored_size: bytes.len() as u64,
            })
            .collect();
        let body = upload(
            &UploadMetadata {
                format: 1,
                task_ref: format!("ALP-{id}"),
                expect_version: version,
                items,
                attribution: Default::default(),
            },
            &vec![bytes; count],
        )
        .unwrap();
        send(
            f.signed(
                Method::POST,
                &format!("{path}/{id}/attachments"),
                body,
                Uuid::new_v4(),
                "application/octet-stream",
            ),
            code,
        )
    };
    let (raw, packed) = encode(b'x');
    add(1, 1, 1, &packed, &raw, 200);
    // 25 retained references to the original 2 MiB raw blob plus its headers exceed 50 MiB.
    let refused = add(1, 2, 24, &packed, packed.bytes(), 400);
    assert_eq!(refused["error"]["code"], "task_attachment_limit");
    let stored = add(1, 2, 1, &packed, packed.bytes(), 200);
    let item = &stored["output"]["data"]["attachments"][0];
    assert_eq!(item["deduplicated"], true);
    assert_eq!(item["stored_size"], raw.len());
    let (other, compressed) = encode(b'y');
    add(2, 1, 1, &compressed, compressed.bytes(), 200);
    let reversed = add(2, 2, 1, &compressed, &other, 200);
    let item = &reversed["output"]["data"]["attachments"][0];
    assert_eq!(item["deduplicated"], true);
    assert_eq!(item["stored_size"], compressed.bytes().len());
    assert_eq!(f.scalar("SELECT count(*) FROM attachment_blobs"), 2);
    assert_eq!(f.scalar("SELECT count(*) FROM task_attachments"), 4);
    assert_eq!(f.scalar("SELECT count(*) FROM events"), 6);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_writes_failed_attachment_receipt_reverts_blob_and_event() {
    use http::Method;
    use serde_json::json;
    use tasks_cli::attachment::{
        envelope,
        frame::{upload, UploadItem, UploadMetadata},
        Limits,
    };
    let mut f = Hosted::new(|_| {});
    let path = format!("/v1/projects/{FIRST}/tasks");
    send(
        f.mutation(
            Method::POST,
            &path,
            &json!({"title":"one","body":""}),
            Uuid::new_v4(),
        ),
        200,
    );
    f.schema.0.batch_execute("CREATE FUNCTION fail_receipt() RETURNS trigger LANGUAGE plpgsql AS $$
          BEGIN RAISE EXCEPTION 'injected terminal storage failure'; END $$;
          CREATE TRIGGER injected BEFORE INSERT ON mutation_receipts FOR EACH ROW EXECUTE FUNCTION fail_receipt();").unwrap();
    let item = envelope::encode(&b"abc"[..], "a.txt", &Limits::PRODUCTION).unwrap();
    let body = upload(
        &UploadMetadata {
            format: 1,
            task_ref: "1".into(),
            expect_version: 1,
            items: vec![UploadItem {
                name: "a.txt".into(),
                original_size: item.original_size(),
                original_sha256: item.sha256().into(),
                stored_size: item.bytes().len() as u64,
            }],
            attribution: Default::default(),
        },
        &[item.bytes()],
    )
    .unwrap();
    let id = Uuid::new_v4();
    let reply = send(
        f.signed(
            Method::POST,
            &format!("{path}/1/attachments"),
            body.clone(),
            id,
            "application/octet-stream",
        ),
        500,
    );
    assert!(reply.get("receipt").is_none());
    assert_eq!(f.scalar("SELECT count(*) FROM attachment_blobs"), 0);
    assert_eq!(f.scalar("SELECT count(*) FROM task_attachments"), 0);
    assert_eq!(f.scalar("SELECT count(*) FROM events"), 1);
    assert_eq!(f.scalar("SELECT version FROM tasks"), 1);
    assert_eq!(f.scalar("SELECT count(*) FROM mutation_receipts"), 1);
    f.schema
        .0
        .batch_execute("DROP TRIGGER injected ON mutation_receipts")
        .unwrap();
    let retry = send(
        f.signed(
            Method::POST,
            &format!("{path}/1/attachments"),
            body,
            id,
            "application/octet-stream",
        ),
        200,
    );
    assert_eq!(retry["output"]["data"]["attachments"][0]["id"], 1);
}
