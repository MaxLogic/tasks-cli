#![cfg(feature = "server")]
use axum::http::Method;
use ed25519_dalek::SigningKey;
use tasks_cli::remote::https::{ClientError, ClientOptions, HttpsClient};
use tasks_cli::server::signatures::SigningIdentity;
use uuid::Uuid;

fn identity() -> SigningIdentity {
    SigningIdentity {
        credential_id: Uuid::new_v4(),
        server_id: Uuid::new_v4(),
        key: SigningKey::from_bytes(&[5; 32]),
    }
}

#[test]
fn configuration_rejects_http_credentials_fragments_and_invalid_timeouts() {
    for url in [
        "http://127.0.0.1",
        "https://user:secret@localhost",
        "https://localhost/path",
        "https://localhost?token=secret",
        "https://localhost#fragment",
    ] {
        assert!(
            matches!(
                HttpsClient::new(url, ClientOptions::default(), identity()),
                Err(ClientError::Configuration(_))
            ),
            "{url}"
        );
    }
    assert!(HttpsClient::new(
        "https://localhost",
        ClientOptions {
            request_timeout: std::time::Duration::ZERO,
            ..Default::default()
        },
        identity()
    )
    .is_err());
}

#[test]
fn trusted_ca_accepts_valid_host_and_rejects_untrusted_wrong_host_and_expired_certificates() {
    let valid = TlsFixture::new("localhost", false, Reply::Ok);
    let client = HttpsClient::new(&valid.url(), valid.options(), identity()).unwrap();
    let response = client.send(Method::GET, "/v1/info", b"", None).unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"{\"fixture\":true}");
    assert!(matches!(
        HttpsClient::new(&valid.url(), ClientOptions::default(), identity())
            .unwrap()
            .send(Method::GET, "/v1/info", b"", None),
        Err(ClientError::Transport)
    ));
    assert_eq!(valid.requests(), 1);
    let wrong = TlsFixture::new("other.invalid", false, Reply::Ok);
    assert!(matches!(
        HttpsClient::new(&wrong.url(), wrong.options(), identity())
            .unwrap()
            .send(Method::GET, "/v1/info", b"", None),
        Err(ClientError::Transport)
    ));
    assert_eq!(wrong.requests(), 0);
    let expired = TlsFixture::new("localhost", true, Reply::Ok);
    assert!(matches!(
        HttpsClient::new(&expired.url(), expired.options(), identity())
            .unwrap()
            .send(Method::GET, "/v1/info", b"", None),
        Err(ClientError::Transport)
    ));
    assert_eq!(expired.requests(), 0);
}

#[test]
fn redirects_never_forward_signatures_and_responses_are_bounded() {
    let target = TlsFixture::new("localhost", false, Reply::Ok);
    let redirect = TlsFixture::new("localhost", false, Reply::Redirect(target.url()));
    let response = HttpsClient::new(&redirect.url(), redirect.options(), identity())
        .unwrap()
        .send(Method::GET, "/v1/info", b"", None);
    assert!(matches!(response, Err(ClientError::Redirect)));
    assert_eq!(target.requests(), 0);
    let large = TlsFixture::new("localhost", false, Reply::Large);
    assert!(matches!(
        HttpsClient::new(&large.url(), large.options(), identity())
            .unwrap()
            .send(Method::GET, "/v1/info", b"", None),
        Err(ClientError::ResponseLimit)
    ));
    let streamed = TlsFixture::new("localhost", false, Reply::LargeStream);
    assert!(matches!(
        HttpsClient::new(&streamed.url(), streamed.options(), identity())
            .unwrap()
            .send(Method::GET, "/v1/info", b"", None),
        Err(ClientError::ResponseLimit)
    ));
}

#[test]
fn declared_response_size_avoids_growing_a_second_large_buffer() {
    let payload = serde_json::Value::String("x".repeat(1024 * 1024));
    let expected = serde_json::to_vec(&payload).unwrap();
    let server = TlsFixture::new(
        "localhost",
        false,
        Reply::JsonRoutes(vec![("/v1/info".into(), payload)]),
    );
    let client = HttpsClient::new(&server.url(), server.options(), identity()).unwrap();
    let reply = client.send(Method::GET, "/v1/info", b"", None).unwrap();
    assert_eq!(reply.body, expected);
    assert!(reply.body.capacity() < expected.len() * 3 / 2);
}

#[test]
fn request_timeout_does_not_resend_an_admitted_write() {
    let fixture = TlsFixture::new("localhost", false, Reply::Stall);
    let mut options = fixture.options();
    options.request_timeout = std::time::Duration::from_millis(500);
    let client = HttpsClient::new(&fixture.url(), options, identity()).unwrap();
    let started = std::time::Instant::now();
    assert!(matches!(
        client.send(Method::POST, "/v1/projects", b"{}", Some(Uuid::new_v4())),
        Err(ClientError::Transport)
    ));
    assert!(started.elapsed() < std::time::Duration::from_millis(1500));
    assert_eq!(fixture.requests(), 1);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn signed_https_round_trip_preserves_encoded_components_and_registered_destination() {
    use tasks_cli::server::Registration;
    let root = tempfile::tempdir().unwrap();
    let schema = support::pg::Schema::new(root.path());
    let server = schema.open();
    let mut signer = identity();
    signer.server_id = server.server_id();
    signer.credential_id = server
        .register(&Registration {
            public_key: signer.key.verifying_key().to_bytes(),
            actor_id: "owner".into(),
            actor_name: "Owner".into(),
            installation_id: Uuid::new_v4(),
            installation_name: "fixture".into(),
        })
        .unwrap();
    let fixture = TlsFixture::new("localhost", false, Reply::Authenticate(Box::new(server)));
    let client = HttpsClient::new(&fixture.url(), fixture.options(), signer).unwrap();
    let receipt = Uuid::new_v4();
    let response = client
        .send(
            Method::POST,
            "/v1/projects/abc/tasks?encoded=%2F&empty=",
            b"exact private body",
            Some(receipt),
        )
        .unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(fixture.requests(), 1);
    assert!(matches!(
        client.send(Method::GET, "/v1/../other", b"", None),
        Err(ClientError::Configuration(_))
    ));
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn tls_gateway_forwards_signatures_to_the_actual_private_rust_listener() {
    use tasks_cli::server::{transport::ServiceState, Registration};
    let root = support::temp::TempDir::new();
    let schema = support::pg::Schema::new(root.path());
    let server = schema.open();
    let mut signer = identity();
    signer.server_id = server.server_id();
    signer.credential_id = server
        .register(&Registration {
            public_key: signer.key.verifying_key().to_bytes(),
            actor_id: "owner".into(),
            actor_name: "Owner".into(),
            installation_id: Uuid::new_v4(),
            installation_name: "fixture".into(),
        })
        .unwrap();
    let log_path = root.path().join("requests.jsonl");
    let backend = HttpBackend::new(
        ServiceState::new(server).with_log_file(std::fs::File::create(&log_path).unwrap()),
    );
    let gateway = TlsFixture::new("localhost", false, Reply::Proxy(backend.address));
    let client = HttpsClient::new(&gateway.url(), gateway.options(), signer).unwrap();
    let info = client.send(Method::GET, "/v1/info", b"", None).unwrap();
    assert_eq!(info.status, 200);
    let value: serde_json::Value = serde_json::from_slice(&info.body).unwrap();
    assert_eq!(value["ready"], true);
    let target = format!("/v1/projects/{}/tasks?encoded=%2F", Uuid::new_v4());
    let write = client
        .send(
            Method::POST,
            &target,
            b"private exact payload",
            Some(Uuid::new_v4()),
        )
        .unwrap();
    // The signature and body passed verification; application dispatch refuses
    // unsupported query parameters. 401 would expose forwarding damage.
    assert_eq!(write.status, 400);

    // A lock wait longer than the old proxy timeout must reach the client.
    let previous_log = std::fs::read_to_string(&log_path).unwrap();
    let mut connection = schema.connect();
    connection
        .batch_execute("BEGIN; LOCK TABLE replay_nonces IN ACCESS EXCLUSIVE MODE")
        .unwrap();
    let previous_requests = gateway.requests();
    let (observed, released, waited) = std::thread::scope(|scope| {
        let request = scope.spawn(|| {
            // A delayed client must not consume the lock-hold interval before
            // transmission, as it did when client elapsed time was the oracle.
            std::thread::sleep(std::time::Duration::from_millis(500));
            client.send(Method::GET, "/v1/info", b"", None)
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while gateway.requests() == previous_requests && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let observed = gateway.requests() == previous_requests + 1;
        if observed {
            // Arrival only coordinates release; the server log below proves the
            // actual PostgreSQL wait, excluding client signing and transmission.
            std::thread::sleep(std::time::Duration::from_millis(3500));
        }
        let released = connection.batch_execute("ROLLBACK");
        // Release and join even on an observation or lock error, before asserting.
        (observed, released, request.join())
    });
    released.expect("release fixture write lock");
    let waited = waited.expect("fixture HTTP request thread panicked");
    assert!(
        observed,
        "gateway must observe the request within five seconds"
    );
    assert_eq!(waited.unwrap().status, 200);
    drop(connection);
    drop(gateway);
    drop(backend);
    let log = std::fs::read_to_string(log_path).unwrap();
    let records = log
        .strip_prefix(previous_log.as_str())
        .expect("request log must append to the completed setup requests")
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 1, "only the waited request follows setup");
    let record = &records[0];
    eprintln!("{record}");
    assert_eq!(record["operation"], "info");
    assert_eq!(record["actor_id"], "owner");
    assert_eq!(record["outcome"], "http_200");
    assert!(record["nonce_ms"].as_f64().unwrap() > 3000.0, "{record}");
    assert!(record["duration_ms"].as_u64().unwrap() < 10000, "{record}");
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn complete_large_export_streams_through_tls_without_a_whole_response_buffer() {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use tasks_cli::{
        remote::https::RemoteExportResponse,
        server::{api, transport::ServiceState, Registration},
    };
    let root = tempfile::tempdir().unwrap();
    let schema = support::pg::Schema::new(root.path());
    let server = schema.open();
    let mut signer = identity();
    signer.server_id = server.server_id();
    signer.credential_id = server
        .register(&Registration {
            public_key: signer.key.verifying_key().to_bytes(),
            actor_id: "owner".into(),
            actor_name: "Owner".into(),
            installation_id: Uuid::new_v4(),
            installation_name: "fixture".into(),
        })
        .unwrap();
    let project = Uuid::new_v4();
    let uri = "/v1/projects".parse().unwrap();
    let bytes =
        serde_json::to_vec(&serde_json::json!({"project_id":project,"name":"export fixture"}))
            .unwrap();
    let headers = signer
        .sign_now(&Method::POST, &uri, &bytes, Some(Uuid::new_v4()))
        .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let auth = server
        .authenticate(&Method::POST, &uri, &headers, now)
        .unwrap();
    assert_eq!(
        api::handle(&server, &auth, &Method::POST, &uri, &bytes)
            .unwrap()
            .status,
        200
    );
    let rules = "exact rules Ω\r\n";
    let body = "x".repeat(1024 * 1024);
    let mut db = schema.connect();
    db.execute("UPDATE project SET rules_markdown=$2,rules_version=2,next_task_number=21 WHERE project_id=$1",
        &[&project.to_string(),&rules.as_bytes()]).unwrap();
    db.execute(
        "INSERT INTO tasks SELECT $1,n,'large '||(n-1),$2,'todo',1,1,1,'P2'
        FROM generate_series(1,20) n",
        &[&project.to_string(), &body.as_bytes()],
    )
    .unwrap();
    struct Probe {
        digest: Sha256,
        bytes: u64,
        largest_write: usize,
    }
    impl Write for Probe {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.digest.update(bytes);
            self.bytes += bytes.len() as u64;
            self.largest_write = self.largest_write.max(bytes.len());
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut expected = Probe {
        digest: Sha256::new(),
        bytes: 0,
        largest_write: 0,
    };
    // Build an independent, incremental digest of the wire format.
    fn frame(out: &mut Probe, kind: &str, text: &str) {
        let sha = tasks_cli::markdown::sha256(text.as_bytes());
        writeln!(
            out,
            "<!-- tasks-cli:canonical-v1:{kind} bytes={} sha256={sha} -->",
            text.len()
        )
        .unwrap();
        out.write_all(text.as_bytes()).unwrap();
        if !text.ends_with('\n') {
            out.write_all(b"\n").unwrap();
        }
        writeln!(
            out,
            "<!-- tasks-cli:canonical-v1:end-{kind} sha256={sha} -->"
        )
        .unwrap();
    }
    write!(&mut expected, "# Task Backlog\n\n> Snapshot export. Recover the ledger from a PostgreSQL backup.\n> Snapshot export omits attachment bytes; 0 attachment(s) on 0 task(s) are listed as metadata.\n\nTask schema: 1\n\nProject: {project}\n\n## Rules\n\n").unwrap();
    frame(&mut expected, "rules", rules);
    write!(&mut expected, "\n\n## todo\n\n").unwrap();
    for n in 1..=20 {
        write!(
            &mut expected,
            "### T-{n:03} large {}\nStatus: todo\nVersion: 1\nDepends on: \nPriority: P2\nBody:\n",
            n - 1
        )
        .unwrap();
        frame(&mut expected, "body", &body);
        writeln!(&mut expected).unwrap();
    }
    let backend = HttpBackend::new(ServiceState::new(server));
    let gateway = TlsFixture::new("localhost", false, Reply::Proxy(backend.address));
    let client = HttpsClient::new(&gateway.url(), gateway.options(), signer).unwrap();
    let mut received = Probe {
        digest: Sha256::new(),
        bytes: 0,
        largest_write: 0,
    };
    let RemoteExportResponse::Complete(summary) = client.export(project, &mut received).unwrap()
    else {
        panic!("export refused")
    };
    assert_eq!(summary.task_count, 20);
    assert_eq!(received.bytes, expected.bytes);
    assert!(received.bytes > 16 * 1024 * 1024);
    assert!(received.largest_write <= tasks_cli::remote::export::CHUNK_BYTES);
    assert_eq!(received.digest.finalize(), expected.digest.finalize());
    assert_eq!(gateway.requests(), 1);
}

mod support;
use support::https::{HttpBackend, Reply, TlsFixture};
