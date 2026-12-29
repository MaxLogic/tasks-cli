//! Isolated PostgreSQL fixtures. Never infer test access from a production setting.
#![allow(dead_code)]
use postgres::{Client, NoTls};
use std::{
    io::Write,
    path::{Path, PathBuf},
};
use tasks_cli::server::{postgres as authority, OwnedServer};
use uuid::Uuid;

pub struct Schema(pub Client, pub String, pub PathBuf);

impl Drop for Schema {
    fn drop(&mut self) {
        self.0
            .batch_execute(&format!("DROP SCHEMA {} CASCADE", self.1))
            .expect("remove this test's schema");
    }
}

/// A separate test lock serializes fixtures across processes. The server must
/// still acquire its own lease. A second owner within a test must fail.
pub fn test_schema(root: &Path) -> (Schema, PathBuf) {
    let source = std::env::var_os("TASKS_TEST_PG_CONFIG")
        .expect("set TASKS_TEST_PG_CONFIG to a dedicated PostgreSQL 19 test connection file");
    let config = zeroize::Zeroizing::new(std::fs::read_to_string(source).unwrap());
    let mut db = Client::connect(config.trim(), NoTls).unwrap();
    db.batch_execute(
        "SET lock_timeout='10min'; SELECT pg_advisory_lock(784182719032); SET lock_timeout='10s'",
    )
    .unwrap();
    let name = format!("tasks_test_{}", Uuid::new_v4().simple());
    db.batch_execute(&format!("CREATE SCHEMA {name}; SET search_path = {name}"))
        .unwrap();
    let cfg = root.join(format!("{name}.cfg"));
    let schema = Schema(db, name, cfg.clone());
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&cfg).unwrap();
    writeln!(file, "{} options=-csearch_path={}", config.trim(), schema.1).unwrap();
    (schema, cfg)
}

impl Schema {
    pub fn new(root: &Path) -> Self {
        let (schema, config) = test_schema(root);
        authority::initialize(&config).unwrap();
        schema
    }
    pub fn open(&self) -> OwnedServer {
        authority::open(&self.2).unwrap()
    }
    pub fn connect(&self) -> Client {
        let config = zeroize::Zeroizing::new(std::fs::read_to_string(&self.2).unwrap());
        Client::connect(config.trim(), NoTls).unwrap()
    }
}
