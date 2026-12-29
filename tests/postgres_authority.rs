#![cfg(feature = "server")]
mod support;
use postgres::{Client, NoTls};
use support::{
    https::{HttpBackend, Reply, TlsFixture},
    remote_fixture::{ok, run},
};
use tasks_cli::server::{maintenance, postgres as authority, transport::ServiceState, OwnedServer};
use tasks_cli::{model::TaskStatus, store};
use uuid::Uuid;

static PG_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Schema(Client, String);
impl Drop for Schema {
    fn drop(&mut self) {
        self.0
            .batch_execute(&format!("DROP SCHEMA {} CASCADE", self.1))
            .expect("remove this test's schema");
    }
}

fn test_schema(root: &std::path::Path) -> (Schema, std::path::PathBuf) {
    let config =
        std::fs::read_to_string(std::env::var_os("TASKS_TEST_PG_CONFIG").expect("test config"))
            .unwrap();
    let mut db = Client::connect(config.trim(), NoTls).unwrap();
    let name = format!("tasks_test_{}", Uuid::new_v4().simple());
    db.batch_execute(&format!("CREATE SCHEMA {name}; SET search_path = {name}"))
        .unwrap();
    let cfg = root.join("pg");
    std::fs::write(
        &cfg,
        format!("{} options=-csearch_path={name}", config.trim()),
    )
    .unwrap();
    (Schema(db, name), cfg)
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_admin() {
    let _serial = PG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let temp = support::temp::TempDir::new();
    let (mut schema, cfg) = test_schema(temp.path());
    let unused = temp.path().join("no-local-storage");
    let admin = |name| {
        support::process::command(env!("CARGO_BIN_EXE_tasks-server"))
            .env("TASKS_PG_CONFIG", &cfg)
            .env("TASKS_NO_SENTRY", "1")
            .arg("--data-root")
            .arg(&unused)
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
    assert!(!unused.exists());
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
    assert!(!unused.exists());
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
    let _serial = PG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        authority::open(&root, &cfg).is_err(),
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
    }
    assert_eq!(authority::open(&root, &cfg).unwrap().server_id(), id);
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
    let _serial = PG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
fn migrate_serve_restart_and_reconcile() {
    let _serial = PG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let config =
        std::fs::read_to_string(std::env::var_os("TASKS_TEST_PG_CONFIG").expect("test config"))
            .unwrap();
    let mut db = Client::connect(config.trim(), NoTls).unwrap();
    let name = format!("tasks_test_{}", Uuid::new_v4().simple());
    db.batch_execute(&format!("CREATE SCHEMA {name}")).unwrap();
    let mut schema = Schema(db, name);
    let temp = support::temp::TempDir::new();
    let cfg = temp.path().join("pg");
    std::fs::write(
        &cfg,
        format!("{} options=-csearch_path={}", config.trim(), schema.1),
    )
    .unwrap();
    let client = temp.path().join("client");
    std::fs::create_dir(&client).unwrap();
    let keys = client.join("key");
    let reg = ok(run(
        &client,
        &["remote", "keygen", "--directory", keys.to_str().unwrap()],
    ));
    let src = temp.path().join("original");
    let old = OwnedServer::initialize(&src).unwrap();
    let id = old.server_id();
    let credential = old.register(&serde_json::from_value(reg).unwrap()).unwrap();
    let extra = old.register(&old.credential(credential).unwrap()).unwrap();
    for token in [credential, extra] {
        for nonce in ["z", "A", "_", "Z", "-"] {
            old.consume_nonce(token, nonce, 1120, 1000).unwrap();
        }
    }
    let mut ids = vec![];
    for key in ["FIX", "WEB"] {
        let source = temp.path().join("seeds");
        let project = Uuid::new_v4();
        store::create_project_db_with_key(&source, &project, Some(key)).unwrap();
        let mut s = store::Store::open_rw(&source, &project.to_string()).unwrap();
        s.create_task(
            "original",
            "Long body \0\u{03a9}",
            TaskStatus::Ready,
            vec![],
        )
        .unwrap();
        drop(s);
        maintenance::import_project(
            &old,
            &store::data_root_project_path(&source, &project.to_string()),
            &format!("{key} name"),
        )
        .unwrap();
        ids.push(project.to_string());
    }
    drop(old);
    authority::import(&src, &cfg).unwrap();
    assert!(authority::import(&src, &cfg).is_err());
    let cache = temp.path().join("cache");
    let orphan = format!("projection-{id}-stale");
    let stale_dir = cache.join(&orphan);
    let sibling = cache.join(format!("projection-{id}-unowned"));
    std::fs::create_dir_all(&stale_dir).unwrap();
    std::fs::create_dir(&sibling).unwrap();
    std::fs::write(stale_dir.join(".tasks-owned-projection"), orphan).unwrap();
    let mut lost = String::new();
    for round in 0..2 {
        let server = authority::open(&temp.path().join("cache"), &cfg).unwrap();
        assert_eq!(server.server_id(), id);
        assert!(sibling.is_dir());
        assert!(!stale_dir.exists());
        assert!(authority::open(&temp.path().join("different"), &cfg).is_err());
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
    let after = authority::open(&temp.path().join("cache"), &cfg).unwrap();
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
    let name = format!("tasks_fresh_{}", Uuid::new_v4().simple());
    schema
        .0
        .batch_execute(&format!("CREATE SCHEMA {name}"))
        .unwrap();
    let fresh = Schema(Client::connect(config.trim(), NoTls).unwrap(), name);
    std::fs::write(
        &cfg,
        format!("{} options=-csearch_path={}", config.trim(), fresh.1),
    )
    .unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_tasks-server"))
        .env("TASKS_PG_CONFIG", &cfg)
        .arg("--data-root")
        .arg(&cache)
        .args(["admin", "init"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let init: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let server = authority::open(&cache, &cfg).unwrap();
    assert_eq!(init, serde_json::json!({"server_id":server.server_id()}));
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG pointing to a dedicated PostgreSQL 19 development database"]
fn lean_projection_direct_pg_reads_and_nonce_lifecycle() {
    let _serial = PG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let config =
        std::fs::read_to_string(std::env::var_os("TASKS_TEST_PG_CONFIG").expect("test config"))
            .unwrap();
    let mut db = Client::connect(config.trim(), NoTls).unwrap();
    let name = format!("tasks_lean_{}", Uuid::new_v4().simple());
    db.batch_execute(&format!("CREATE SCHEMA {name}")).unwrap();
    let schema = Schema(db, name);
    let temp = support::temp::TempDir::new();
    let cfg = temp.path().join("pg");
    std::fs::write(
        &cfg,
        format!("{} options=-csearch_path={}", config.trim(), schema.1),
    )
    .unwrap();
    let client = temp.path().join("client");
    std::fs::create_dir(&client).unwrap();
    let keys = client.join("key");
    let reg = ok(run(
        &client,
        &["remote", "keygen", "--directory", keys.to_str().unwrap()],
    ));
    let src = temp.path().join("original");
    let old = OwnedServer::initialize(&src).unwrap();
    let id = old.server_id();
    let credential = old.register(&serde_json::from_value(reg).unwrap()).unwrap();
    let mut ids = vec![];
    for key in ["ALP", "BET"] {
        let source = temp.path().join("seeds");
        let project = Uuid::new_v4();
        store::create_project_db_with_key(&source, &project, Some(key)).unwrap();
        let mut s = store::Store::open_rw(&source, &project.to_string()).unwrap();
        s.create_task("alpha title", "body text", TaskStatus::Ready, vec![])
            .unwrap();
        drop(s);
        maintenance::import_project(
            &old,
            &store::data_root_project_path(&source, &project.to_string()),
            &format!("{key} project"),
        )
        .unwrap();
        ids.push(project.to_string());
    }
    drop(old);
    authority::import(&src, &cfg).unwrap();

    let cache = temp.path().join("cache");
    let server = authority::open(&cache, &cfg).unwrap();

    // 1. Lazy startup: no project SQLite files materialized on boot.
    let projection_root = std::fs::read_dir(&cache)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().starts_with("projection-"))
        .expect("projection dir")
        .path();
    assert!(
        !projection_root.join("projects").exists(),
        "lazy startup must not materialize project SQLite files eagerly"
    );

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
    //    must work without materializing project SQLite files.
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
    assert!(
        !projection_root.join("projects").exists(),
        "direct PG reads must not materialize project SQLite files"
    );

    // 4. Write + upload + download + export on project 0: verify lean SQLite projection.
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

    // Inspect the disposable SQLite projection for project 0: zero blob bytes,
    // zero mutation receipts, zero imports, and only 1 tiny watermark row in events.
    let sqlite_path = projection_root
        .join("projects")
        .join(&ids[0])
        .join("TASKS.sqlite");
    let conn = rusqlite::Connection::open_with_flags(
        &sqlite_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let blob_len: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(length(envelope)), 0) FROM attachment_blobs",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        blob_len, 0,
        "projection SQLite must not duplicate attachment envelopes"
    );
    let receipt_count: i64 = conn
        .query_row("SELECT count(*) FROM mutation_receipts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        receipt_count, 0,
        "projection SQLite must not store mutation receipts"
    );
    let event_count: i64 = conn
        .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        event_count, 1,
        "projection SQLite must retain only the event watermark"
    );
    let event_snap: String = conn
        .query_row("SELECT snapshot_json FROM events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(event_snap, "{}");
    drop(conn);

    // Project 1 was never queried via SQLite, so it still is not materialized.
    assert!(!projection_root.join("projects").join(&ids[1]).exists());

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
fn projection_concurrency_foreign_keys_and_eviction() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;

    let _serial = PG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let config =
        std::fs::read_to_string(std::env::var_os("TASKS_TEST_PG_CONFIG").expect("test config"))
            .unwrap();
    let mut db = Client::connect(config.trim(), NoTls).unwrap();
    let name = format!("tasks_r123_{}", Uuid::new_v4().simple());
    db.batch_execute(&format!("CREATE SCHEMA {name}")).unwrap();
    let schema = Schema(db, name);
    let temp = support::temp::TempDir::new();
    let cfg = temp.path().join("pg");
    std::fs::write(
        &cfg,
        format!("{} options=-csearch_path={}", config.trim(), schema.1),
    )
    .unwrap();
    let client = temp.path().join("client");
    std::fs::create_dir(&client).unwrap();
    let keys = client.join("key");
    let reg = ok(run(
        &client,
        &["remote", "keygen", "--directory", keys.to_str().unwrap()],
    ));
    let src = temp.path().join("original");
    let old = OwnedServer::initialize(&src).unwrap();
    let id = old.server_id();
    let credential = old.register(&serde_json::from_value(reg).unwrap()).unwrap();
    let mut ids = vec![];
    for (idx, key) in ["ALP", "BET"].iter().enumerate() {
        let source = temp.path().join("seeds");
        let project = Uuid::new_v4();
        store::create_project_db_with_key(&source, &project, Some(key)).unwrap();
        let mut s = store::Store::open_rw(&source, &project.to_string()).unwrap();
        s.create_task("original title", "first body", TaskStatus::Ready, vec![])
            .unwrap();
        if idx == 0 {
            // Seed ~2.5 MiB of markdown in ALP so a paused HTTP export fills
            // Channel(2) + socket buffers and stays blocked mid-stream.
            let big_body =
                "Export payload line for WAL snapshot concurrency verification.\n".repeat(1000);
            for n in 2..=42 {
                s.create_task(&format!("bulk {n}"), &big_body, TaskStatus::Ready, vec![])
                    .unwrap();
            }
        }
        drop(s);
        maintenance::import_project(
            &old,
            &store::data_root_project_path(&source, &project.to_string()),
            &format!("{key} project"),
        )
        .unwrap();
        ids.push(project.to_string());
    }
    drop(old);
    authority::import(&src, &cfg).unwrap();

    let cache = temp.path().join("cache");
    let server = authority::open(&cache, &cfg).unwrap();
    let projection_root = std::fs::read_dir(&cache)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().starts_with("projection-"))
        .expect("projection dir")
        .path();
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

    // --- R2: foreign project keys resolve owner even when owner is unmaterialized ---
    assert!(!projection_root.join("projects").join(&ids[1]).exists());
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
    // Rename BET -> GAM, evict idle projections, and verify live key cache reflects GAM.
    exec(&["--project", &ids[1], "project-key", "--set", "GAM"]);
    state.evict_idle_projections();
    assert!(!projection_root.join("projects").join(&ids[1]).exists());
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

    // --- R3: viewer tasks snapshot token survives projection eviction ---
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
    assert!(!projection_root.join("projects").join(&ids[0]).exists());

    // A change in the working set must not affect native page tokens.
    state.evict_idle_projections();
    assert!(
        !projection_root.join("projects").join(&ids[0]).exists(),
        "idle projection must be evicted"
    );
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

    // Read ONLY HTTP status line and headers so ExportWriter stalls with its
    // ProjectReadGuard + SQLite WAL read transaction still open.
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
        "export must preserve its original WAL snapshot"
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
        let server = authority::open(&root.path().join("host"), &cfg).unwrap();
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

    fn assert_no_project_files(&self) {
        let root = self.root.path().join("host");
        if root.exists() {
            for entry in std::fs::read_dir(root).unwrap() {
                assert!(
                    !entry.unwrap().path().join("projects").exists(),
                    "project reads must not materialize working copies"
                );
            }
        }
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pg19_reads() {
    use serde_json::json;
    let _serial = PG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
    let _serial = PG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
fn pg19_reads_upgrade_from_v1() {
    let _serial = PG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
    let _serial = PG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
    let _serial = PG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
    assert!(authority::open(&temp.path().join("host"), &cfg).is_err());
    schema
        .0
        .batch_execute(
            "ALTER TABLE tasks ENABLE TRIGGER update_search; DROP INDEX task_search_terms",
        )
        .unwrap();
    assert!(authority::open(&temp.path().join("host"), &cfg).is_err());
}

impl Hosted {
    fn signer(&self) -> tasks_cli::remote::signing::SigningIdentity {
        let tasks_cli::remote::config::Profile::Remote {
            server_id,
            credential_id,
            credential_file,
            ..
        } = tasks_cli::remote::config::load(&self.client).unwrap()
        else {
            panic!("expected remote profile")
        };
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
    let _serial = PG_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
    let mut held = [f.export(), f.export()];
    for paused in &mut held {
        paused.read_exact(&mut [0u8; 1000]).unwrap();
    }
    assert_eq!(f.readers(), 2);
    assert_eq!(f.export().status(), http::StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(f.exec(&["show", "20"])["version"], 2);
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
