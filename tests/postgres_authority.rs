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

struct Schema(Client, String);
impl Drop for Schema {
    fn drop(&mut self) {
        self.0
            .batch_execute(&format!("DROP SCHEMA {} CASCADE", self.1))
            .expect("remove this test's schema");
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG pointing to a dedicated PostgreSQL 18 development database"]
fn migrate_serve_restart_and_reconcile() {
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
