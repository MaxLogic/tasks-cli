//! These checks run in debug and hook builds too. Missing configuration must
//! never enable a different storage engine or create an unenrolled backlog.
mod support;
use support::process::command;

#[test]
fn an_unenrolled_client_has_no_backlog() {
    let root = support::temp::TempDir::new();
    let client = root.path().join("client");
    let project = root.path().join("repo");
    std::fs::create_dir(&project).unwrap();
    let cli = || {
        let mut cmd = command(env!("CARGO_BIN_EXE_tasks"));
        cmd.current_dir(&project)
            .arg("--data-root")
            .arg(&client)
            .env_remove("TASKS_WINDOWS_EXE")
            .env_remove("TASKS_PROJECT")
            .env("TASKS_CLIENT_DIR", root.path().join("identity"));
        cmd
    };
    let failed = cli()
        .args(["init", "--key", "DEMO", "--root"])
        .arg(&project)
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(2), "{failed:?}");
    assert!(String::from_utf8_lossy(&failed.stderr).contains("enrolled server profile"));
    assert!(!project.join(".tasks.json").exists());
    assert!(!client.exists());
    let help = cli().arg("--help").output().unwrap();
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    for retired in [
        "bulk-import",
        "  import ",
        "  backup ",
        "  migrate ",
        "  doctor ",
    ] {
        assert!(!help.contains(retired), "{retired} remains in help");
    }
    for flag in ["--route-root", "--windows-exe"] {
        let retired = cli().args([flag, "unused", "--help"]).output().unwrap();
        assert_eq!(retired.status.code(), Some(2), "{flag} is still accepted");
    }
    let keys = root.path().join("keys");
    let out = cli()
        .args(["remote", "keygen", "--directory"])
        .arg(&keys)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(keys.join("signing-key.pem").is_file());
    std::fs::create_dir_all(&client).unwrap();
    std::fs::write(client.join("client.toml"), "backend = \"local\"\n").unwrap();
    let out = cli().arg("list").output().unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("client.toml") && error.contains("HTTPS"),
        "{error}"
    );
    assert!(!client.join("projects").exists());
}

#[test]
#[cfg(feature = "server")]
fn only_postgresql_administration_is_available() {
    let root = support::temp::TempDir::new();
    let run = |args: &[&str]| {
        command(env!("CARGO_BIN_EXE_tasks-server"))
            .current_dir(root.path())
            .env_remove("TASKS_PG_CONFIG")
            .args(args)
            .output()
            .unwrap()
    };
    for args in [
        &["admin", "init"][..],
        &["admin", "migrate"],
        &["admin", "info"],
        &["serve"],
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(5), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("TASKS_PG_CONFIG"),
            "{out:?}"
        );
    }
    for args in [&["admin", "--help"][..], &["--help"]] {
        let out = run(args);
        assert!(out.status.success());
        let help = String::from_utf8(out.stdout).unwrap();
        for retired in [
            "--data-root",
            "import-postgres",
            "import-project",
            "backup",
            "restore",
        ] {
            assert!(!help.contains(retired), "{retired} remains in help");
        }
    }
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
}
