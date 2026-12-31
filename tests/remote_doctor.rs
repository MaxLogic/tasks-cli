#![cfg(feature = "server")]
mod support;

use serde_json::{json, Value};
use std::{fs, path::Path};
use support::{
    https::{Reply, TlsFixture},
    remote_fixture::{ok, run, Fixture},
};
use tasks_cli::remote::{
    config::{self, Profile},
    pending::{PendingStore, PendingWrite},
};
use uuid::Uuid;

const ARGS: &[&str] = &["remote", "doctor"];
const PRIVATE: &str = "DO_NOT_ECHO_PRIVATE_CONTENT";

fn failed(root: &Path, stage: &str) -> Value {
    let output = run(root, ARGS);
    assert_eq!(
        output.status.code(),
        Some(5),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    let text = std::str::from_utf8(&output.stderr).unwrap();
    assert!(
        !text.contains(PRIVATE) && !text.contains("https://") && !text.contains("signing-key.pem")
    );
    let reply: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(reply["schema_version"], 1);
    assert_eq!(reply["error"]["code"], "remote_doctor");
    assert_eq!(reply["error"]["stage"], stage);
    assert!(reply["error"]["message"].as_str().unwrap().len() > 20);
    assert!(reply["data"]["timings_ms"]["total"].is_number());
    reply
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn signed_info_counts_pending_without_replaying_or_changing_client_state() {
    let f = Fixture::new_binary();
    let root = &f.clients[0];
    let Profile::Remote {
        server_id,
        credential_id,
        ..
    } = config::load(root).unwrap();
    let pending = PendingWrite::new(
        server_id,
        credential_id,
        "POST",
        "/v1/projects",
        json!({"name": PRIVATE}),
    )
    .unwrap();
    let store = PendingStore::new(root).unwrap();
    store.save(&pending).unwrap();
    let path = root.join(format!("client/pending/{}.json", pending.request_id));
    let bytes = fs::read(&path).unwrap();
    let profile = fs::read(root.join("client.toml")).unwrap();
    let mut db = f.schema.connect();
    let mut counts = || {
        db.query_one(
            "SELECT (SELECT count(*) FROM replay_nonces),
                    (SELECT count(*) FROM projects),
                    (SELECT count(*) FROM mutation_receipts)",
            &[],
        )
        .unwrap()
    };
    let prior = counts();
    let before = f.gateway.requests();
    let probes = f.gateway.clean_probes();
    let reply = ok(run(root, ARGS));
    let data = &reply["data"];
    assert_eq!(reply["schema_version"], 1);
    assert_eq!(data["command"], "remote_doctor");
    assert_eq!(data["pending_count"], 1);
    assert_eq!(data["client_protocol"], 2);
    assert_eq!(data["server_protocol"], 2);
    assert_eq!(data["identity_verified"], true);
    for stage in [
        "profile",
        "credential",
        "pending",
        "dns",
        "connect",
        "tls",
        "info",
        "total",
    ] {
        assert!(
            data["timings_ms"][stage].as_f64().unwrap() >= 0.0,
            "{stage}"
        );
    }
    let text = support::process::command(env!("CARGO_BIN_EXE_tasks"))
        .arg("--data-root")
        .arg(root)
        .args(ARGS)
        .output()
        .unwrap();
    assert!(text.status.success());
    let text = String::from_utf8(text.stdout).unwrap();
    for phrase in [
        "DNS",
        "TCP",
        "TLS",
        "Signed",
        "protocol",
        "Pending requests 1",
        "tasks remote pending",
    ] {
        assert!(text.contains(phrase), "{text}");
    }
    for secret in [
        PRIVATE.to_string(),
        credential_id.to_string(),
        pending.request_id.to_string(),
        f.gateway.url(),
    ] {
        assert!(!text.contains(&secret) && !reply.to_string().contains(&secret));
    }
    assert_eq!(f.gateway.requests() - before, 2);
    assert_eq!(
        f.gateway.clean_probes() - probes,
        2,
        "TLS probes closed cleanly"
    );
    let after = counts();
    assert_eq!(after.get::<_, i64>(0), prior.get::<_, i64>(0) + 2);
    for i in [1, 2] {
        assert_eq!(after.get::<_, i64>(i), prior.get::<_, i64>(i));
    }
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert_eq!(fs::read(root.join("client.toml")).unwrap(), profile);
    assert_eq!(store.list().unwrap(), vec![pending.request_id]);
}

#[test]
#[ignore = "uses isolated synthetic enrollment"]
fn help_and_profile_failures_never_initialize_or_repair_a_store() {
    let temp = support::temp::TempDir::new();
    let missing = temp.path().join(PRIVATE);
    let help = run(&missing, &["remote", "doctor", "--help"]);
    assert!(help.status.success());
    assert!(String::from_utf8(help.stdout)
        .unwrap()
        .contains("read-only"));
    failed(&missing, "profile");
    let text = support::process::command(env!("CARGO_BIN_EXE_tasks"))
        .arg("--data-root")
        .arg(&missing)
        .args(ARGS)
        .output()
        .unwrap();
    assert_eq!(text.status.code(), Some(5));
    assert!(text.stdout.is_empty());
    let message = String::from_utf8(text.stderr).unwrap();
    assert!(message.contains("failed at profile") && message.contains("remote configure --help"));
    assert!(!message.contains(PRIVATE));
    assert!(!missing.exists());
    fs::create_dir(&missing).unwrap();
    fs::write(missing.join("client.toml"), PRIVATE).unwrap();
    failed(&missing, "profile");
    let f = Fixture::new();
    let mut profile = config::load(&f.clients[0]).unwrap();
    // The test endpoint is IPv4 only. A slower failed IPv6 attempt must
    // leave a chance for the other address within the configured budget.
    let Profile::Remote {
        connect_timeout_seconds,
        ..
    } = &mut profile;
    *connect_timeout_seconds = 1;
    config::save(&missing, &profile).unwrap();
    let before = f.gateway.requests();
    let report = ok(run(&missing, ARGS));
    assert_eq!(report["data"]["pending_count"], 0);
    assert!(!missing.join("client").exists());
    let Profile::Remote {
        credential_file, ..
    } = profile;
    fs::write(&credential_file, PRIVATE).unwrap();
    failed(&missing, "credential");
    fs::remove_file(credential_file).unwrap();
    failed(&missing, "credential");
    assert_eq!(f.gateway.requests(), before + 1);
    assert_eq!(fs::read_dir(&missing).unwrap().count(), 1);
    fs::write(missing.join("client"), PRIVATE).unwrap();
    failed(&missing, "pending");
    assert_eq!(
        fs::read(missing.join("client")).unwrap(),
        PRIVATE.as_bytes()
    );
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn distinguishes_network_trust_identity_and_protocol_failures_without_following_redirects() {
    let f = Fixture::new();
    let root = &f.clients[0];
    let original = config::load(root).unwrap();
    let Profile::Remote {
        server_id: expected,
        ..
    } = &original;
    let before = f.gateway.requests();
    let mut profile = original.clone();
    let Profile::Remote { private_ca, .. } = &mut profile;
    *private_ca = None;
    failed_with(root, &profile, "tls");
    let mut profile = original.clone();
    let Profile::Remote { server_url, .. } = &mut profile;
    *server_url = "https://127.0.0.1:0".into();
    failed_with(root, &profile, "connect");
    assert_eq!(f.gateway.requests(), before);
    let mut profile = original.clone();
    let Profile::Remote { server_id, .. } = &mut profile;
    *server_id = Uuid::new_v4();
    failed_with(root, &profile, "identity");
    let mut profile = original.clone();
    let Profile::Remote { credential_id, .. } = &mut profile;
    *credential_id = Uuid::new_v4();
    failed_with(root, &profile, "authentication");
    for (stage, reply) in [
        (
            "identity",
            Reply::JsonRoutes(vec![(
                "/v1/info".into(),
                json!({"ready":true,"server_id":Uuid::new_v4(),"protocol_version":2}),
            )]),
        ),
        (
            "protocol",
            Reply::JsonRoutes(vec![(
                "/v1/info".into(),
                json!({"ready":true,"server_id":expected,"protocol_version":9,"detail":PRIVATE}),
            )]),
        ),
        (
            "protocol",
            Reply::JsonRoutes(vec![("/v1/info".into(), json!({"detail":PRIVATE}))]),
        ),
        (
            "readiness",
            Reply::JsonRoutes(vec![(
                "/v1/info".into(),
                json!({"ready":false,"server_id":expected,"protocol_version":2}),
            )]),
        ),
        (
            "redirect",
            Reply::Redirect(format!("{}/{}", f.gateway.url(), PRIVATE)),
        ),
    ] {
        let proxy = TlsFixture::new("localhost", false, reply);
        let mut profile = original.clone();
        let Profile::Remote {
            server_url,
            private_ca,
            ..
        } = &mut profile;
        *server_url = proxy.url();
        *private_ca = proxy.options().private_ca;
        let result = failed_with(root, &profile, stage);
        assert!(result["data"]["timings_ms"]["info"].is_number());
        assert_eq!(proxy.requests(), 1);
    }
    assert_eq!(f.gateway.requests(), before + 2);
}

fn failed_with(root: &Path, profile: &Profile, stage: &str) -> Value {
    config::save(root, profile).unwrap();
    failed(root, stage)
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn gateway_outages_do_not_suggest_a_protocol_change_or_print_the_gateway_body() {
    let f = Fixture::new();
    let root = &f.clients[0];
    let mut profile = config::load(root).unwrap();
    let mut stages = Vec::new();
    for (status, body) in [
        (502, String::new()),
        (503, format!("<html>{PRIVATE}</html>")),
    ] {
        let proxy = TlsFixture::new("127.0.0.1", false, Reply::GatewayError(status, body));
        let Profile::Remote {
            server_url,
            private_ca,
            ..
        } = &mut profile;
        *server_url = proxy.ipv4_url();
        *private_ca = proxy.options().private_ca;
        config::save(root, &profile).unwrap();
        let output = run(root, ARGS);
        assert_eq!(output.status.code(), Some(5));
        assert!(output.stdout.is_empty());
        let reply: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert!(!reply.to_string().contains(PRIVATE));
        assert_eq!(proxy.requests(), 1);
        stages.push(reply["error"]["stage"].clone());
    }
    assert_eq!(stages, ["info", "info"]);
}
