#![cfg(feature = "server")]
mod support;

use serde_json::{json, Value};
use support::{
    https::{Reply, TlsFixture},
    remote_fixture::{ok, run},
    temp::TempDir,
};
use tasks_cli::remote::{
    config::{self, Profile},
    credentials,
    pending::PendingStore,
    signing::PROTOCOL_VERSION,
};
use uuid::Uuid;

fn client(root: &TempDir, id: Uuid, credential: Uuid, routes: Vec<(String, Value)>) -> TlsFixture {
    let gateway = TlsFixture::new("localhost", false, Reply::JsonRoutes(routes));
    config::save(
        root.path(),
        &Profile::Remote {
            server_url: gateway.url(),
            server_id: id,
            credential_id: credential,
            credential_file: root.path().join("client/signing-key.pem"),
            private_ca: gateway.options().private_ca,
            connect_timeout_seconds: 10,
            request_timeout_seconds: 30,
        },
    )
    .unwrap();
    gateway
}

fn reply(data: Value) -> Value {
    json!({"output":{"schema_version":1,"project_id":null,"data":data},"text":"test\n"})
}

#[test]
fn directory_commands_need_no_workspace_and_never_launch_a_non_url() {
    let root = TempDir::new();
    credentials::generate_key(&root.path().join("client")).unwrap();
    let gateway = client(
        &root,
        Uuid::new_v4(),
        Uuid::new_v4(),
        vec![
            (
                "/v1/directory?key=APP".into(),
                reply(json!({"command":"projects","items":[{"name":"App"}]})),
            ),
            (
                "/v1/directory".into(),
                reply(json!({"command":"projects","items":[{"name":"App"},{"name":"Other"}]})),
            ),
            (
                "/v1/report?hours=4&limit=3&changes_offset=6&decisions_offset=3".into(),
                reply(json!({"command":"report","changes":[],"decisions":[]})),
            ),
            (
                "/v1/links/APP-007".into(),
                reply(json!({
                    "command":"links","source":"APP-007",
                    "items":[{"id":2,"kind":"relates","target":"UI-008"}]
                })),
            ),
        ],
    );
    assert_eq!(
        ok(run(root.path(), &["projects", "app"]))["data"]["items"][0]["name"],
        "App"
    );
    assert_eq!(
        ok(run(root.path(), &["projects"]))["data"]["items"][1]["name"],
        "Other"
    );
    assert_eq!(
        ok(run(
            root.path(),
            &[
                "report",
                "--hours",
                "4",
                "--limit",
                "3",
                "--decisions-offset",
                "3",
                "--changes-offset",
                "6"
            ]
        ))["data"]["command"],
        "report"
    );
    assert_eq!(
        ok(run(root.path(), &["links", "app-7"]))["data"]["items"][0]["target"],
        "UI-008"
    );
    let rejected = run(
        root.path(),
        &[
            "open-link",
            "app-7",
            "2",
            "--browser",
            "edge",
            "--profile",
            "Profile 1",
        ],
    );
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("only issue and evidence"));
    assert_eq!(gateway.requests(), 5);
}

#[test]
fn link_write_requires_support_and_recovers_only_a_matching_receipt() {
    let root = TempDir::new();
    credentials::generate_key(&root.path().join("client")).unwrap();
    let id = Uuid::new_v4();
    let credential = Uuid::new_v4();
    let pending = PendingStore::new(root.path()).unwrap();
    let info = |caps: Value| {
        (
            "/v1/info".into(),
            json!({
                "server_id":id, "ready":true, "protocol_version":PROTOCOL_VERSION, "capabilities":caps
            }),
        )
    };
    let old = client(&root, id, credential, vec![info(json!([]))]);
    let args = ["link", "app-7", "ui-8"];
    let refused = run(root.path(), &args);
    assert!(!refused.status.success());
    assert!(pending.list().unwrap().is_empty());
    assert_eq!(old.requests(), 1);

    let interrupted = client(
        &root,
        id,
        credential,
        vec![
            info(json!(["task-links-v1"])),
            ("/v1/links".into(), json!({})),
        ],
    );
    assert_eq!(run(root.path(), &args).status.code(), Some(5));
    assert_eq!(interrupted.requests(), 2);
    let requests = pending.list().unwrap();
    assert_eq!(requests.len(), 1);
    let request = pending.load(requests[0]).unwrap();
    assert_eq!(
        request.payload,
        json!({"source":"APP-007","kind":"relates","target":"UI-008"})
    );
    assert_eq!(request.method, "POST");
    assert_eq!(request.target, "/v1/links");
    let recovery = ok(run(root.path(), &["viewer", "recovery"]));
    assert_eq!(recovery["data"]["items"][0]["operation"], "link");
    let mut confirmed = reply(json!({"command":"link","id":43}));
    confirmed["receipt"] = json!({"request_id":request.request_id,"route":"POST /v1/links",
        "payload_sha256":request.payload_sha256().unwrap(),"status":200});
    let recovered = client(&root, id, credential, vec![("/v1/links".into(), confirmed)]);
    let result = ok(run(
        root.path(),
        &["remote", "reconcile", &request.request_id.to_string()],
    ));
    assert_eq!(result["data"]["id"], 43);
    assert!(pending.list().unwrap().is_empty());
    assert_eq!(recovered.requests(), 1);

    let removing = client(
        &root,
        id,
        credential,
        vec![
            info(json!(["task-links-v1"])),
            ("/v1/links".into(), json!({})),
        ],
    );
    assert_eq!(
        run(root.path(), &["unlink", "app-7", "43"]).status.code(),
        Some(5)
    );
    let requests = pending.list().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        pending.load(requests[0]).unwrap().payload,
        json!({"source":"APP-007","remove":43})
    );
    assert_eq!(removing.requests(), 2);
    let recovery = ok(run(root.path(), &["viewer", "recovery"]));
    assert_eq!(recovery["data"]["items"][0]["operation"], "unlink");
}
