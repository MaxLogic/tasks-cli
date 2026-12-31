#![cfg(feature = "server")]
mod support;
use support::cli::Cli;

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn pages_omit_bodies_and_show_preserves_rules_text_and_dependencies() {
    let c = Cli::new();
    let file = c.root.path().join("body.md");
    let body = "first\r\nsecond Ω\r\nthird";
    let rules = "keep this rule\r\nsecond rule";
    std::fs::write(&file, rules).unwrap();
    c.ok(&[
        "rules",
        "set",
        "--body-file",
        file.to_str().unwrap(),
        "--expect-version",
        "1",
    ]);
    std::fs::write(&file, body).unwrap();
    c.create("one", "");
    c.create("two", "");
    c.create("three", "1");
    c.move_to(2, 1, "done");
    let page = c.ok(&["list", "--open", "--limit", "1"]);
    assert_eq!(page["items"][0]["id"], 1);
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["has_more"], true);
    assert_eq!(page["next_after"], "P2:T-001");
    let tail = c.ok(&[
        "list",
        "--open",
        "--after",
        page["next_after"].as_str().unwrap(),
    ]);
    assert_eq!(tail["items"].as_array().unwrap().len(), 1);
    assert_eq!(tail["items"][0]["id"], 3);
    let result = c.ok(&["search", "second Ω"]);
    assert_eq!(result["items"].as_array().unwrap().len(), 3);
    assert!(result["items"][0].get("body").is_none());
    let detail = c.ok(&["show", "3", "--rules"]);
    assert_eq!(detail["body"], body);
    assert_eq!(detail["rules"], rules);
    assert_eq!(detail["dependency_summaries"][0]["title"], "one");
    for limit in ["0", "101"] {
        assert_eq!(c.run(&["list", "--limit", limit]).status.code(), Some(2));
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn literal_search_treats_wildcards_as_text_and_folds_ascii() {
    let c = Cli::new();
    for title in ["100% complete", "under_score", r"back\slash", "MiXeD Case"] {
        c.create(title, "");
    }
    for (query, id) in [("%", 1), ("_", 2), (r"\", 3), ("mixed case", 4)] {
        let data = c.ok(&["search", query]);
        assert_eq!(data["items"].as_array().unwrap().len(), 1);
        assert_eq!(data["items"][0]["id"], id);
    }
}
