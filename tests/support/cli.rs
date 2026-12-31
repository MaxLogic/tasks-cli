//! Signed subprocesses against a single isolated PostgreSQL authority.
#![allow(dead_code)]
use super::{hosted::Host, process};
use serde_json::Value as Json;
use std::{fs, process::Output};
use tempfile::TempDir;
use uuid::Uuid;

pub struct Cli {
    pub host: Host,
    pub root: TempDir,
    pub id: Uuid,
}

impl Cli {
    pub fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let host = Host::new(root.path(), id);
        fs::write(root.path().join("body.md"), "body").unwrap();
        Self { host, root, id }
    }

    pub fn run(&self, args: &[&str]) -> Output {
        process::command(env!("CARGO_BIN_EXE_tasks"))
            .args([
                "--data-root",
                self.root.path().to_str().unwrap(),
                "--project",
                &self.id.to_string(),
                "--format",
                "json",
            ])
            .args(args)
            .output()
            .unwrap()
    }

    pub fn ok(&self, args: &[&str]) -> Json {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Json>(&output.stdout).unwrap()["data"].clone()
    }

    pub fn create(&self, title: &str, deps: &str) -> u64 {
        let body = self.root.path().join("body.md");
        let mut args = vec![
            "create",
            "--title",
            title,
            "--body-file",
            body.to_str().unwrap(),
            "--status",
            "todo",
        ];
        if !deps.is_empty() {
            args.extend(["--deps", deps]);
        }
        self.ok(&args)["id"].as_u64().unwrap()
    }

    pub fn status(&self, id: u64, version: u64, status: &str) -> Output {
        self.run(&[
            "update",
            &format!("T-{id}"),
            "--expect-version",
            &version.to_string(),
            "--status",
            status,
        ])
    }

    pub fn move_to(&self, id: u64, version: u64, status: &str) -> u64 {
        let output = self.status(id, version, status);
        assert!(
            output.status.success(),
            "T-{id} -> {status}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let data = serde_json::from_slice::<Json>(&output.stdout).unwrap()["data"].clone();
        assert_eq!(data["status"], status);
        data["version"].as_u64().unwrap()
    }

    pub fn list(&self, extra: &[&str]) -> Vec<u64> {
        let mut args = vec!["list"];
        args.extend_from_slice(extra);
        self.ok(&args)["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_u64().unwrap())
            .collect()
    }
}
