#![cfg(feature = "server")]
//! Project keys in task IDs (`DAK-12`): assignment, uniqueness, parsing,
//! output, cross-project enrichment. Every test
//! uses its own temporary data root and real subprocesses.

mod support;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use support::hosted::Host;

struct Env {
    host: Host,
    temp: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("temp");
        let host = Host::with_seed(&temp.path().join("data"), |_| {});
        Self { host, temp }
    }

    fn data(&self) -> PathBuf {
        self.temp.path().join("data")
    }

    fn root(&self, name: &str) -> PathBuf {
        let root = self.temp.path().join(name);
        fs::create_dir_all(&root).expect("root");
        root
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = support::process::command(env!("CARGO_BIN_EXE_tasks"));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        command
            .arg("--data-root")
            .arg(self.data())
            .args(args)
            .env_remove("TASKS_WINDOWS_EXE")
            .env_remove("TASKS_PROJECT");
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("tasks")
    }

    fn run_stdin(&self, args: &[&str], stdin: &str) -> Output {
        use std::io::Write;
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("tasks");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(stdin.as_bytes())
            .expect("write stdin");
        child.wait_with_output().expect("tasks output")
    }

    /// JSON `data` of a successful command.
    fn json(&self, args: &[&str]) -> Value {
        let mut all = vec!["--format", "json"];
        all.extend_from_slice(args);
        let output = self.run(&all);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).expect("JSON")["data"].clone()
    }

    fn text(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("UTF-8")
    }

    /// `init --key`, returning the project UUID.
    fn init(&self, name: &str, key: &str) -> String {
        let root = self.root(name);
        self.json(&["init", "--root", s(&root), "--key", key])["project_id"]
            .as_str()
            .expect("project id")
            .to_string()
    }

    fn create(&self, project: &str, title: &str, extra: &[&str]) -> Value {
        let mut args = vec![
            "--project",
            project,
            "create",
            "--title",
            title,
            "--body-file",
            "-",
            "--status",
            "todo",
        ];
        args.extend_from_slice(extra);
        let mut all = vec!["--format", "json"];
        all.extend_from_slice(&args);
        let output = self.run_stdin(&all, "body\n");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).expect("JSON")["data"].clone()
    }

    fn projects(&self) -> i64 {
        self.host
            .schema
            .connect()
            .query_one("SELECT count(*) FROM projects", &[])
            .unwrap()
            .get(0)
    }

    fn bindings(&self) -> usize {
        tasks_cli::registry::list_bindings(&self.data())
            .map(|registry| registry.bindings.len())
            .unwrap_or(0)
    }
}

fn s(path: &Path) -> &str {
    path.to_str().expect("UTF-8 path")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn init_requires_a_valid_key_and_creates_nothing_without_one() {
    let env = Env::new();
    let root = env.root("app");
    for (args, needle) in [
        (vec!["init", "--root", s(&root)], "--key"),
        (vec!["init", "--root", s(&root), "--key", "A"], "2-6"),
        (vec!["init", "--root", s(&root), "--key", "ABCDEFG"], "2-6"),
        (vec!["init", "--root", s(&root), "--key", "1AB"], "letter"),
        (vec!["init", "--root", s(&root), "--key", "T"], "reserved"),
        (vec!["init", "--root", s(&root), "--key", "t"], "reserved"),
        (vec!["init", "--root", s(&root), "--key", "A-B"], "letters"),
    ] {
        let output = env.run(&args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {}",
            stderr(&output)
        );
        assert!(
            stderr(&output).contains(needle),
            "{args:?}: {}",
            stderr(&output)
        );
    }
    assert_eq!(env.projects(), 0);
    assert_eq!(env.bindings(), 0);
    assert!(!root.join(".tasks.json").exists());

    // Case folding: the key is stored uppercase.
    let data = env.json(&["init", "--root", s(&root), "--key", "dak"]);
    assert_eq!(data["project_key"], "DAK");
    let project = data["project_id"].as_str().unwrap();
    assert_eq!(
        env.json(&["--project", project, "project-key"])["project_key"],
        "DAK"
    );
    assert!(env
        .text(&["--project", project, "project-key"])
        .contains("project_key: DAK"));
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn reserved_keys_are_refused_as_project_keys() {
    let env = Env::new();
    let root = env.root("app");
    for key in ["utf", "UTF", "SHA", "iso", "IEEE", "cve", "X86"] {
        let output = env.run(&["init", "--root", s(&root), "--key", key]);
        assert_eq!(output.status.code(), Some(2), "{key}: {}", stderr(&output));
        let message = stderr(&output);
        assert!(message.contains("reserved"), "{key}: {message}");
        assert!(
            message
                .to_ascii_uppercase()
                .contains(&key.to_ascii_uppercase()),
            "{key}: {message}"
        );
    }
    assert_eq!(env.projects(), 0);
    assert_eq!(env.bindings(), 0);

    // A non-reserved key is unaffected; project-key --set also refuses.
    let project = env.init("app", "DAK");
    let set = env.run(&["--project", &project, "project-key", "--set", "SHA"]);
    assert_eq!(set.status.code(), Some(2), "{}", stderr(&set));
    assert!(stderr(&set).contains("reserved"), "{}", stderr(&set));
    assert_eq!(
        env.json(&["--project", &project, "project-key"])["project_key"],
        "DAK"
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn a_taken_key_returns_conflict_without_binding_and_names_the_owner() {
    let env = Env::new();
    let owner = env.init("owner-app", "DAK");
    let other = env.root("other-app");
    let output = env.run(&["init", "--root", s(&other), "--key", "dak"]);
    assert_eq!(output.status.code(), Some(4), "{}", stderr(&output));
    let message = stderr(&output);
    assert!(message.contains("DAK"), "{message}");
    assert!(message.contains(&owner), "{message}");
    assert_eq!(env.projects(), 1, "no second published project");
    assert_eq!(env.bindings(), 1, "no second binding");
    assert!(!other.join(".tasks.json").exists());

    // Re-initializing the owner's root with its own key is accepted; with a
    // different key it is refused without changing the stored key.
    let again = env.json(&["init", "--root", s(&env.root("owner-app")), "--key", "DAK"]);
    assert_eq!(again["project_id"], owner.as_str());
    let changed = env.run(&["init", "--root", s(&env.root("owner-app")), "--key", "DS"]);
    assert_eq!(changed.status.code(), Some(2), "{}", stderr(&changed));
    assert!(
        stderr(&changed).contains("another key"),
        "{}",
        stderr(&changed)
    );
    assert_eq!(
        env.json(&["--project", &owner, "project-key"])["project_key"],
        "DAK"
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn concurrent_inits_with_one_key_have_exactly_one_winner() {
    for round in 0..3 {
        let env = Env::new();
        let first = env.root("first");
        let second = env.root("second");
        let spawn = |root: &Path| {
            env.command(&["init", "--root", s(root), "--key", "DUP"])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("init")
        };
        let a = spawn(&first);
        let b = spawn(&second);
        let a = a.wait_with_output().expect("a");
        let b = b.wait_with_output().expect("b");
        let codes = [a.status.code(), b.status.code()];
        assert_eq!(
            codes.iter().filter(|code| **code == Some(0)).count(),
            1,
            "round {round}: {codes:?}\n{}\n{}",
            stderr(&a),
            stderr(&b)
        );
        assert!(
            codes.contains(&Some(4)),
            "round {round}: exit codes {codes:?}\nfirst stderr: {}\nsecond stderr: {}",
            stderr(&a),
            stderr(&b)
        );
        let (winner, loser_root, loser) = if a.status.success() {
            (&first, &second, &b)
        } else {
            (&second, &first, &a)
        };
        assert!(stderr(loser).contains("already used"), "{}", stderr(loser));
        assert!(winner.join(".tasks.json").is_file());
        assert!(!loser_root.join(".tasks.json").exists());
        assert_eq!(env.projects(), 1, "round {round}");
        assert_eq!(env.bindings(), 1, "round {round}");
        assert_eq!(
            env.host
                .schema
                .connect()
                .query_one(
                    "SELECT project_key FROM project JOIN projects USING(project_id)",
                    &[]
                )
                .unwrap()
                .get::<_, String>(0),
            "DUP"
        );
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn ids_parse_in_every_accepted_form_and_foreign_keys_exit_3() {
    let env = Env::new();
    let dak = env.init("DelphiAiKit", "DAK");
    let ds = env.init("DelphiSemantics", "DS");
    env.create(&dak, "first", &[]);
    env.create(&ds, "semantics one", &[]);
    for form in ["DAK-1", "dak-001", "T-1", "t-1", "1", "001"] {
        let shown = env.json(&["--project", &dak, "show", form]);
        assert_eq!(shown["id"], 1, "{form}");
        assert_eq!(shown["display_id"], "DAK-001", "{form}");
    }
    // Another project's key: exit 3, naming that project and its root.
    let foreign = env.run(&["--project", &dak, "show", "DS-1"]);
    assert_eq!(foreign.status.code(), Some(3), "{}", stderr(&foreign));
    let message = stderr(&foreign);
    assert!(message.contains("DS-001"), "{message}");
    assert!(message.contains(&ds), "{message}");
    assert!(message.contains("DelphiSemantics"), "{message}");
    // A key no project has is also not found.
    let unknown = env.run(&["--project", &dak, "show", "ZZ-1"]);
    assert_eq!(unknown.status.code(), Some(3), "{}", stderr(&unknown));
    assert!(
        stderr(&unknown).contains("no project"),
        "{}",
        stderr(&unknown)
    );
    // Dependencies stay within one project.
    let dep = env.run_stdin(
        &[
            "--project",
            &dak,
            "create",
            "--title",
            "x",
            "--body-file",
            "-",
            "--deps",
            "DS-1",
        ],
        "b\n",
    );
    assert_eq!(dep.status.code(), Some(3), "{}", stderr(&dep));
    assert_eq!(env.projects(), 2);
    let second = env.create(&dak, "second", &["--deps", "dak-1"]);
    assert_eq!(second["display_id"], "DAK-002");
    let update = env.json(&[
        "--project",
        &dak,
        "update",
        "DAK-2",
        "--expect-version",
        "1",
        "--deps",
        "T-1",
    ]);
    assert_eq!(update["display_id"], "DAK-002");
    let history = env.json(&["--project", &dak, "history", "2"]);
    assert_eq!(history["display_id"], "DAK-002");
    // Malformed input is still a usage error.
    let bad = env.run(&["--project", &dak, "show", "DAK-x"]);
    assert_eq!(bad.status.code(), Some(2), "{}", stderr(&bad));
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn output_shows_keyed_ids_and_unkeyed_projects_keep_t_ids() {
    let env = Env::new();
    let dak = env.init("app", "DAK");
    env.create(&dak, "base", &[]);
    env.create(&dak, "dependent", &["--deps", "DAK-1"]);

    let list = env.text(&["--project", &dak, "list", "--open"]);
    assert!(list.contains("DAK-001\tP2\ttodo\tv1\tbase"), "{list}");
    assert!(
        list.contains("DAK-002\tP2\ttodo\tv1\tdependent\t[DAK-001]"),
        "{list}"
    );
    assert!(!list.contains("T-00"), "{list}");
    let json = env.json(&["--project", &dak, "list", "--open"]);
    assert_eq!(json["items"][1]["id"], 2);
    assert_eq!(json["items"][1]["display_id"], "DAK-002");
    assert_eq!(json["items"][1]["deps"], serde_json::json!([1]));

    let show = env.text(&["--project", &dak, "show", "DAK-2"]);
    assert!(show.starts_with("id: DAK-002\n"), "{show}");
    assert!(
        show.contains("depends_on: DAK-001\ttodo\tv1\tbase"),
        "{show}"
    );
    let show = env.json(&["--project", &dak, "show", "DAK-2"]);
    assert_eq!(show["dependency_summaries"][0]["display_id"], "DAK-001");

    let unlocks = env.text(&["--project", &dak, "unlocks"]);
    assert!(unlocks.starts_with("DAK-001\t"), "{unlocks}");
    let search = env.json(&["--project", &dak, "search", "dependent"]);
    assert_eq!(search["items"][0]["display_id"], "DAK-002");
    let ranked = env.json(&["--project", &dak, "search", "dependent", "--ranked"]);
    assert_eq!(ranked["items"][0]["display_id"], "DAK-002");
    let created = env.run_stdin(
        &[
            "--project",
            &dak,
            "create",
            "--title",
            "third",
            "--body-file",
            "-",
        ],
        "b\n",
    );
    assert!(
        String::from_utf8_lossy(&created.stdout).starts_with("id: DAK-003\n"),
        "{}",
        String::from_utf8_lossy(&created.stdout)
    );
    let missing = env.run(&["--project", &dak, "show", "DAK-99"]);
    assert_eq!(missing.status.code(), Some(3));
    assert!(stderr(&missing).contains("DAK-099"), "{}", stderr(&missing));

    // The completion guard names prerequisites with the key.
    let guard = env.run(&[
        "--format",
        "json",
        "--project",
        &dak,
        "update",
        "DAK-2",
        "--expect-version",
        "1",
        "--status",
        "done",
    ]);
    assert_eq!(guard.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&guard.stderr).unwrap();
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("DAK-001 (todo)"),
        "{error}"
    );
    assert_eq!(
        error["error"]["open_prerequisites"]["prerequisites"][0]["display_id"],
        "DAK-001"
    );

    let out = env.temp.path().join("export.md");
    env.text(&["--project", &dak, "export", "--out", s(&out)]);
    let exported = fs::read_to_string(&out).unwrap();
    assert!(exported.contains("### DAK-002 dependent\n"), "{exported}");
    assert!(exported.contains("Depends on: DAK-001\n"), "{exported}");
    assert!(!exported.contains("### T-"), "{exported}");

    // Existing unkeyed authorities continue using T-N.
    drop(env);
    let temp = tempfile::tempdir().unwrap();
    let plain = uuid::Uuid::new_v4();
    let host = Host::new(&temp.path().join("data"), plain);
    let env = Env { host, temp };
    let plain = plain.to_string();
    env.create(&plain, "legacy", &[]);
    let list = env.text(&["--project", &plain, "list", "--open"]);
    assert!(list.starts_with("T-001\tP2\ttodo\tv1\tlegacy"), "{list}");
    assert_eq!(
        env.json(&["--project", &plain, "show", "T-1"])["display_id"],
        "T-001"
    );
    let key = env.json(&["--project", &plain, "project-key"]);
    assert_eq!(key["project_key"], Value::Null);
    assert!(env
        .text(&["--project", &plain, "project-key"])
        .contains("project_key: none"));
    let out = env.temp.path().join("plain.md");
    env.text(&["--project", &plain, "export", "--out", s(&out)]);
    assert!(fs::read_to_string(&out)
        .unwrap()
        .contains("### T-001 legacy\n"));
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn enrich_resolves_keys_across_projects_and_project_key_set_guards_uniqueness() {
    let env = Env::new();
    let dak = env.init("dak", "DAK");
    let ds = env.init("ds", "DS");
    env.create(&dak, "Kit task", &[]);
    env.create(&ds, "Semantics task", &[]);
    let input = "See DAK-1, DS-1, T-1, UTF-8, ZZ-4 and DAK-9.\n";
    let output = env.run_stdin(&["--project", &ds, "enrich"], input);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "See DAK-1 (Kit task), DS-1 (Semantics task), T-1 (Semantics task), UTF-8, ZZ-4 and DAK-9.\n"
    );
    assert!(stderr(&output).contains("DAK-9"), "{}", stderr(&output));
    assert!(!stderr(&output).contains("ZZ"), "{}", stderr(&output));
    let json = env.run_stdin(&["--format", "json", "--project", &ds, "enrich"], input);
    let data = &serde_json::from_slice::<Value>(&json.stdout).unwrap()["data"];
    assert_eq!(data["replacements"], 3);
    assert_eq!(data["unknown_ids"], serde_json::json!([]));
    assert_eq!(data["unknown_refs"], serde_json::json!(["DAK-9"]));

    // project-key --set to a taken key is a hosted conflict.
    let taken = env.run(&["--project", &ds, "project-key", "--set", "dak"]);
    assert_eq!(taken.status.code(), Some(4), "{}", stderr(&taken));
    assert!(stderr(&taken).contains(&dak), "{}", stderr(&taken));
    assert_eq!(
        env.json(&["--project", &ds, "project-key"])["project_key"],
        "DS"
    );
    let bad = env.run(&["--project", &ds, "project-key", "--set", "9X"]);
    assert_eq!(bad.status.code(), Some(2));

    // Changing a key: old mentions stay as written and no longer resolve.
    let set = env.json(&["--project", &ds, "project-key", "--set", "sem"]);
    assert_eq!(set["project_key"], "SEM");
    assert_eq!(set["previous_key"], "DS");
    assert_eq!(
        env.json(&["--project", &ds, "show", "SEM-1"])["title"],
        "Semantics task"
    );
    let old = env.run(&["--project", &ds, "show", "DS-1"]);
    assert_eq!(old.status.code(), Some(3));
    let output = env.run_stdin(&["--project", &dak, "enrich"], "DS-1 and SEM-1\n");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "DS-1 and SEM-1 (Semantics task)\n"
    );
    // The body was not rewritten.
    assert_eq!(env.json(&["--project", &ds, "show", "SEM-1"])["version"], 1);
    // Setting the same key again is a no-op success.
    let same = env.json(&["--project", &ds, "project-key", "--set", "SEM"]);
    assert_eq!(same["previous_key"], "SEM");
}

#[test]
fn the_public_project_key_fixture_is_valid_and_unique() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/project-keys.csv");
    let temp = tempfile::tempdir().unwrap();
    let copy = temp.path().join("project-keys.csv");
    fs::copy(&source, &copy).unwrap();
    let text = fs::read_to_string(&copy).unwrap();
    let mut lines = text.lines();
    let header = lines.next().unwrap().split(',').collect::<Vec<_>>();
    assert_eq!(
        header,
        ["key", "project_name", "project_path", "project_id"]
    );
    let mut keys = std::collections::HashSet::new();
    let mut ids = std::collections::HashSet::new();
    let mut rows = 0;
    for line in lines.filter(|line| !line.trim().is_empty()) {
        let fields = line.split(',').collect::<Vec<_>>();
        assert_eq!(fields.len(), 4, "{line}");
        let key = tasks_cli::model::parse_project_key(fields[0])
            .unwrap_or_else(|error| panic!("{line}: {error}"));
        assert_eq!(key, fields[0], "keys are written uppercase: {line}");
        assert!(keys.insert(key), "duplicate key: {line}");
        let id = uuid::Uuid::parse_str(fields[3]).unwrap_or_else(|_| panic!("{line}"));
        assert!(ids.insert(id), "duplicate project: {line}");
        rows += 1;
    }
    assert!(rows > 0);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn viewer_payloads_carry_the_key_and_display_ids() {
    let env = Env::new();
    let dak = env.init("app", "DAK");
    env.create(&dak, "base", &[]);
    env.create(&dak, "dependent", &["--deps", "DAK-1"]);
    let request = env.temp.path().join("tasks.json");
    fs::write(&request, r#"{"query":"dak-2"}"#).unwrap();
    let tasks = env.json(&[
        "--project",
        &dak,
        "viewer",
        "tasks",
        "--request-file",
        s(&request),
    ]);
    assert_eq!(tasks["project_key"], "DAK");
    assert_eq!(tasks["total_count"], 1, "a KEY-N query is an ID match");
    assert_eq!(tasks["items"][0]["display_id"], "DAK-002");
    let show = env.json(&["--project", &dak, "viewer", "show", "DAK-2"]);
    assert_eq!(show["project_key"], "DAK");
    assert_eq!(show["display_id"], "DAK-002");
    assert_eq!(show["dependency_summaries"][0]["display_id"], "DAK-001");
    let projects_request = env.temp.path().join("projects.json");
    fs::write(&projects_request, "{}").unwrap();
    let projects = env.json(&["viewer", "projects", "--request-file", s(&projects_request)]);
    assert_eq!(projects["items"][0]["project_key"], "DAK");
    fs::write(&projects_request, r#"{"query":"dak"}"#).unwrap();
    let found = env.json(&["viewer", "projects", "--request-file", s(&projects_request)]);
    assert_eq!(found["total_count"], 1, "projects are searchable by key");
    let update = env.temp.path().join("update.json");
    fs::write(&update, r#"{"id":2,"expect_version":1,"changes":{}}"#).unwrap();
    let empty = env.run(&[
        "--format",
        "json",
        "--project",
        &dak,
        "viewer",
        "update",
        "--request-file",
        s(&update),
    ]);
    assert_eq!(empty.status.code(), Some(2), "{}", stderr(&empty));
    assert!(
        stderr(&empty).contains("viewer update DAK-002"),
        "{}",
        stderr(&empty)
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn t_followed_by_digits_is_never_a_key() {
    for key in ["T12", "t1", "T0", "T123456"] {
        assert!(
            tasks_cli::model::parse_project_key(key).is_err(),
            "{key} accepted"
        );
    }
    assert!(tasks_cli::model::parse_project_key("TA1").is_ok());
    let env = Env::new();
    let root = env.root("app");
    let output = env.run(&["init", "--root", s(&root), "--key", "T12"]);
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert!(stderr(&output).contains("reserved"), "{}", stderr(&output));
    assert_eq!(env.projects(), 0);
}
