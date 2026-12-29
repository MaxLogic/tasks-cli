#![cfg(feature = "server")]
mod support;
use axum::http::{HeaderValue, Method, Uri};
use ed25519_dalek::SigningKey;
use support::pg::Schema;
use tasks_cli::server::postgres as authority;
use tasks_cli::server::signatures::SigningIdentity;
use tasks_cli::server::{OwnedServer, Registration, ServiceError};
use uuid::Uuid;

fn signed_fixture() -> (support::Database, OwnedServer, SigningIdentity) {
    let root = support::Database::new();
    let server = root.schema.open();
    let credential = server.register(&registration()).unwrap();
    let signer = SigningIdentity {
        credential_id: credential,
        server_id: server.server_id(),
        key: SigningKey::from_bytes(&[7; 32]),
    };
    (root, server, signer)
}

#[test]
fn upgrade_refusal_advertises_the_supported_protocol() {
    use axum::response::IntoResponse;
    let reply = ServiceError::UpgradeRequired {
        code: "client_upgrade_required",
        message: "update required".into(),
        receipt: None,
    }
    .into_response();
    assert_eq!(reply.status(), 426);
    assert_eq!(reply.headers()["upgrade"], "tasks-protocol/2");
}

fn download_headers(signer: &SigningIdentity, signed_length: bool) -> http::HeaderMap {
    let uri: Uri = download_uri();
    use axum::http::HeaderMap;
    use base64::{engine::general_purpose::STANDARD, Engine};
    use ed25519_dalek::Signer;

    // Construct the protocol-2 wire profile independently of the client signer and
    // shared signature-base builder so future client changes cannot rewrite it.

    let component = if signed_length {
        " \"content-length\""
    } else {
        ""
    };
    let parameters = format!(
            "(\"@method\" \"@path\" \"@query\" \"content-type\" \"content-digest\" \"x-tasks-server-id\" \"x-tasks-protocol-version\"{component});created=1000;expires=1120;nonce=\"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\";alg=\"ed25519\";keyid=\"{}\"",
            signer.credential_id
        );
    let length_line = if signed_length {
        "\"content-length\": 0\n"
    } else {
        ""
    };
    let base = format!(
            "\"@method\": GET\n\"@path\": {uri}\n\"@query\": ?\n\"content-type\": application/json\n\"content-digest\": sha-256=:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=:\n\"x-tasks-server-id\": {}\n\"x-tasks-protocol-version\": 2\n{length_line}\"@signature-params\": {parameters}",
            signer.server_id
        );
    let mut headers = HeaderMap::new();
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    headers.insert(
        "content-digest",
        HeaderValue::from_static("sha-256=:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=:"),
    );
    headers.insert(
        "x-tasks-server-id",
        signer.server_id.to_string().parse().unwrap(),
    );
    headers.insert("x-tasks-protocol-version", HeaderValue::from_static("2"));
    headers.insert("content-length", HeaderValue::from_static("0"));
    headers.insert(
        "signature-input",
        format!("tasks={parameters}").parse().unwrap(),
    );
    headers.insert(
        "signature",
        format!(
            "tasks=:{}:",
            STANDARD.encode(signer.key.sign(base.as_bytes()).to_bytes())
        )
        .parse()
        .unwrap(),
    );
    headers
}
fn download_uri() -> Uri {
    "/v1/projects/11111111-1111-4111-8111-111111111111/tasks/1/attachments/1"
        .parse()
        .unwrap()
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn download_unsigned_zero_length_survives_proxy_header_changes() {
    check_download_header_changes(false);
}
#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn legacy_download_signed_zero_length_survives_proxy_header_changes() {
    check_download_header_changes(true);
}
fn check_download_header_changes(signed: bool) {
    for arrived in [false, true] {
        let (_root, server, signer) = signed_fixture();
        let mut headers = download_headers(&signer, signed);
        if !arrived {
            headers.remove("content-length");
        }
        server
            .authenticate(&Method::GET, &download_uri(), &headers, 1000)
            .unwrap_or_else(|e| panic!("signed={signed} arrived={arrived}: {e}"))
            .check_body(b"")
            .unwrap();
        assert!(
            server
                .authenticate(&Method::GET, &download_uri(), &headers, 1000)
                .is_err(),
            "nonce must be consumed"
        );
    }
}
#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn download_nonzero_length_is_refused_even_with_a_valid_signature() {
    let (_root, server, signer) = signed_fixture();
    let headers = signer
        .sign_with_content_type(
            &Method::GET,
            &download_uri(),
            b"x",
            None,
            1000,
            &[0; 32],
            "application/json",
        )
        .unwrap();
    assert!(matches!(
        server.authenticate(&Method::GET, &download_uri(), &headers, 1000),
        Err(ServiceError::Unauthorized(_))
    ));
}
#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn download_invalid_lengths_and_tampering_do_not_consume_nonce() {
    for length in ["1", "00", "-1", "invalid"] {
        let (_root, server, signer) = signed_fixture();
        let mut headers = download_headers(&signer, false);
        headers.insert("content-length", length.parse().unwrap());
        assert!(matches!(
            server.authenticate(&Method::GET, &download_uri(), &headers, 1000),
            Err(ServiceError::Unauthorized(_))
        ));
        headers.remove("content-length");
        server
            .authenticate(&Method::GET, &download_uri(), &headers, 1000)
            .unwrap();
    }
    let (_root, server, signer) = signed_fixture();
    let mut headers = download_headers(&signer, false);
    headers.append("content-length", HeaderValue::from_static("0"));
    assert!(server
        .authenticate(&Method::GET, &download_uri(), &headers, 1000)
        .is_err());
    let mut headers = download_headers(&signer, false);
    headers.insert(
        "content-digest",
        HeaderValue::from_static("sha-256=:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=:"),
    );
    assert!(server
        .authenticate(&Method::GET, &download_uri(), &headers, 1000)
        .is_err());
    server
        .authenticate(
            &Method::GET,
            &download_uri(),
            &download_headers(&signer, false),
            1000,
        )
        .unwrap();
}

#[test]
fn empty_get_signature_matches_an_independently_written_rfc_base() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use ed25519_dalek::Signer;
    let signer = SigningIdentity {
        server_id: "11111111-1111-4111-8111-111111111111".parse().unwrap(),
        credential_id: "22222222-2222-4222-8222-222222222222".parse().unwrap(),
        key: SigningKey::from_bytes(&[7; 32]),
    };
    let headers = signer
        .sign(
            &Method::GET,
            &"/v1/info".parse().unwrap(),
            b"",
            None,
            1000,
            &[0; 32],
        )
        .unwrap();
    let base=concat!(
        "\"@method\": GET\n",
        "\"@path\": /v1/info\n",
        "\"@query\": ?\n",
        "\"content-type\": application/json\n",
        "\"content-digest\": sha-256=:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=:\n",
        "\"x-tasks-server-id\": 11111111-1111-4111-8111-111111111111\n",
        "\"x-tasks-protocol-version\": 2\n",
        "\"@signature-params\": (\"@method\" \"@path\" \"@query\" \"content-type\" \"content-digest\" \"x-tasks-server-id\" \"x-tasks-protocol-version\");created=1000;expires=1120;nonce=\"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\";alg=\"ed25519\";keyid=\"22222222-2222-4222-8222-222222222222\""
    );
    let expected = format!(
        "tasks=:{}:",
        STANDARD.encode(signer.key.sign(base.as_bytes()).to_bytes())
    );
    assert_eq!(headers["signature"].to_str().unwrap(), expected);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn invalid_registration_errors_do_not_echo_supplied_values() {
    let root = tempfile::tempdir().unwrap();
    let schema = Schema::new(root.path());
    let input = root.path().join("bad.json");
    std::fs::write(&input, br#"{"public_key":"PRIVATE_VALUE_MUST_NOT_APPEAR"}"#).unwrap();
    let result = support::process::command(env!("CARGO_BIN_EXE_tasks-server"))
        .env("TASKS_PG_CONFIG", &schema.2)
        .args([
            "admin",
            "register",
            "--registration-file",
            input.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(5));
    assert!(!String::from_utf8_lossy(&result.stderr).contains("PRIVATE_VALUE_MUST_NOT_APPEAR"));
    assert!(result.stdout.is_empty());
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn signatures_bind_exact_encoded_path_query_body_and_registered_identity() {
    let (_root, server, signer) = signed_fixture();
    let uri: Uri = "/v1/projects/abc/tasks?a=%2F&b=2".parse().unwrap();
    let receipt = Uuid::new_v4();
    let headers = signer
        .sign(
            &Method::POST,
            &uri,
            b"exact body",
            Some(receipt),
            1000,
            &[8; 32],
        )
        .unwrap();
    let authenticated = server
        .authenticate(&Method::POST, &uri, &headers, 1000)
        .unwrap();
    authenticated.check_body(b"exact body").unwrap();
    assert!(authenticated.check_body(b"changed body").is_err());
    let mut context = tasks_cli::model::Attribution {
        actor_id: Some("forged".into()),
        actor_name: Some("forged".into()),
        machine_id: Some(Uuid::new_v4()),
        registered_machine_name: Some("forged".into()),
        ..Default::default()
    };
    authenticated.apply_identity(&mut context);
    assert_eq!(context.actor_id.as_deref(), Some("owner"));
    assert_eq!(
        context.machine_id,
        Some(authenticated.registration.installation_id)
    );
    assert_eq!(context.request_id, receipt);
    assert_eq!(
        context.actor_authority,
        tasks_cli::model::AttributionSource::Credential
    );
    assert!(server
        .authenticate(&Method::POST, &uri, &headers, 1000)
        .is_err());
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn tampered_metadata_and_invalid_signatures_cannot_consume_replay_capacity() {
    let (root, server, signer) = signed_fixture();
    let uri: Uri = "/v1/info?encoded=%2F".parse().unwrap();
    let headers = signer
        .sign(&Method::GET, &uri, b"", None, 1000, &[1; 32])
        .unwrap();
    for fault in [
        "method",
        "path",
        "query",
        "type",
        "digest",
        "server",
        "signature",
        "version",
        "duplicate-version",
        "duplicate",
        "algorithm",
        "components",
        "extra-signature",
        "duplicate-param",
        "compression",
    ] {
        let mut bad = headers.clone();
        let method = if fault == "method" {
            Method::HEAD
        } else {
            Method::GET
        };
        let target = match fault {
            "path" => "/other?encoded=%2F",
            "query" => "/v1/info?encoded=/",
            _ => "/v1/info?encoded=%2F",
        }
        .parse()
        .unwrap();
        match fault {
            "type" => {
                bad.insert("content-type", HeaderValue::from_static("text/plain"));
            }
            "digest" => {
                bad.insert(
                    "content-digest",
                    HeaderValue::from_static(
                        "sha-256=:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=:",
                    ),
                );
            }
            "server" => {
                bad.insert(
                    "x-tasks-server-id",
                    Uuid::new_v4().to_string().parse().unwrap(),
                );
            }
            "version" => {
                bad.insert("x-tasks-protocol-version", HeaderValue::from_static("3"));
            }
            "duplicate-version" => {
                bad.append("x-tasks-protocol-version", HeaderValue::from_static("2"));
            }
            "signature" => {
                bad.insert("signature", HeaderValue::from_static("tasks=:AA==:"));
            }
            "duplicate" => {
                bad.append("content-type", HeaderValue::from_static("application/json"));
            }
            "algorithm" | "components" | "extra-signature" | "duplicate-param" => {
                let value = bad["signature-input"].to_str().unwrap().to_owned();
                let value = match fault {
                    "algorithm" => value.replace("ed25519", "rsa-pss-sha512"),
                    "components" => value.replace("\"@query\" ", ""),
                    "extra-signature" => format!("{value}, other=(\"@method\")"),
                    _ => format!("{value};created=1000"),
                };
                bad.insert("signature-input", value.parse().unwrap());
            }
            "compression" => {
                bad.insert("content-encoding", HeaderValue::from_static("gzip"));
            }
            _ => {}
        }
        assert!(
            server.authenticate(&method, &target, &bad, 1000).is_err(),
            "{fault}"
        );
    }
    let mut connection = root.schema.connect();
    let count: i64 = connection
        .query_one("SELECT count(*) FROM replay_nonces", &[])
        .unwrap()
        .get(0);
    assert_eq!(count, 0);
    server
        .authenticate(&Method::GET, &uri, &headers, 1000)
        .unwrap();
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn clock_window_revocation_and_fresh_signatures_preserve_reconciliation_identity() {
    let (_root, server, signer) = signed_fixture();
    let uri: Uri = "/v1/projects/example/tasks".parse().unwrap();
    let receipt = Uuid::new_v4();
    for (created, accepted) in [(1030, true), (1031, false), (850, true), (849, false)] {
        let nonce = [(created % 256) as u8; 32];
        let headers = signer
            .sign(&Method::POST, &uri, b"{}", Some(receipt), created, &nonce)
            .unwrap();
        assert_eq!(
            server
                .authenticate(&Method::POST, &uri, &headers, 1000)
                .is_ok(),
            accepted,
            "{created}"
        );
    }
    for nonce in [[17; 32], [18; 32]] {
        let headers = signer
            .sign(&Method::POST, &uri, b"{}", Some(receipt), 1000, &nonce)
            .unwrap();
        let auth = server
            .authenticate(&Method::POST, &uri, &headers, 1000)
            .unwrap();
        assert_eq!(auth.idempotency_key, Some(receipt));
    }
    server.revoke(signer.credential_id).unwrap();
    let headers = signer
        .sign(&Method::POST, &uri, b"{}", Some(receipt), 1000, &[19; 32])
        .unwrap();
    assert!(matches!(
        server.authenticate(&Method::POST, &uri, &headers, 1000),
        Err(ServiceError::Unauthorized(_))
    ));
}

struct HttpFixture {
    address: std::net::SocketAddr,
    signer: SigningIdentity,
    state: tasks_cli::server::transport::ServiceState,
    _backend: support::https::HttpBackend,
    root: support::Database,
    project: Uuid,
}
impl HttpFixture {
    fn new() -> Self {
        Self::with_log_file(None)
    }
    fn with_log_file(log: Option<std::fs::File>) -> Self {
        let mut root = support::Database::new();
        let project = Uuid::new_v4();
        let id = project.to_string();
        let db = &mut root.schema.0;
        db.execute("INSERT INTO project VALUES ($1,'',1,2,NULL)", &[&id])
            .unwrap();
        db.execute("INSERT INTO projects VALUES ($1,'fixture')", &[&id])
            .unwrap();
        db.execute(
            "INSERT INTO tasks VALUES ($1,1,'fixture','PRIVATE_STORED_BODY','todo',1,1,1,'P2')",
            &[&id],
        )
        .unwrap();
        let server = root.schema.open();
        let signer = SigningIdentity {
            credential_id: server.register(&registration()).unwrap(),
            server_id: server.server_id(),
            key: SigningKey::from_bytes(&[7; 32]),
        };
        let mut state = tasks_cli::server::transport::ServiceState::new(server);
        if let Some(file) = log {
            state = state.with_log_file(file);
        }
        let backend = support::https::HttpBackend::new(state.clone());
        Self {
            address: backend.address,
            signer,
            state,
            _backend: backend,
            root,
            project,
        }
    }
    fn headers(
        &self,
        method: &Method,
        target: &str,
        body: &[u8],
        nonce: u8,
    ) -> axum::http::HeaderMap {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let uri: Uri = target.parse().unwrap();
        let key = tasks_cli::server::signatures::is_mutation(method, &uri).then(Uuid::new_v4);
        self.signer
            .sign(method, &uri, body, key, now, &[nonce; 32])
            .unwrap()
    }
    fn connect(
        &self,
        method: &Method,
        target: &str,
        headers: &axum::http::HeaderMap,
        length: usize,
    ) -> std::net::TcpStream {
        use std::io::Write;
        let mut stream = std::net::TcpStream::connect(self.address).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(8)))
            .unwrap();
        write!(stream,"{method} {target} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {length}\r\n").unwrap();
        for (name, value) in headers {
            write!(stream, "{name}: {}\r\n", value.to_str().unwrap()).unwrap();
        }
        write!(stream, "\r\n").unwrap();
        stream
    }
    fn response(mut stream: std::net::TcpStream) -> String {
        use std::io::Read;
        let mut bytes = String::new();
        stream.read_to_string(&mut bytes).unwrap();
        bytes
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn request_logs_include_registered_actor_and_refusals_without_private_request_content() {
    use std::io::Write;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("requests.jsonl");
    let fixture = HttpFixture::with_log_file(Some(std::fs::File::create(&path).unwrap()));
    let project = fixture.project;
    let target = format!("/v1/projects/{project}/tasks?session_title=PRIVATE_QUERY");
    let body = b"PRIVATE_BODY_AND_PROMPT";
    let mut headers = fixture.headers(&Method::POST, &target, body, 125);
    headers.insert("authorization", "Bearer PRIVATE_TOKEN".parse().unwrap());
    headers.insert("x-forwarded-user", "PRIVATE_FORGED_ACTOR".parse().unwrap());
    let mut stream = fixture.connect(&Method::POST, &target, &headers, body.len());
    stream.write_all(body).unwrap();
    assert!(HttpFixture::response(stream).starts_with("HTTP/1.1 400"));
    assert!(HttpFixture::response(fixture.connect(
        &Method::GET,
        "/v1/info",
        &Default::default(),
        0
    ))
    .starts_with("HTTP/1.1 401"));
    let target = format!("/v1/projects/{project}/query");
    let body = br#"{"operation":"attachments","id":"1","all":false,"limit":100}"#;
    let headers = fixture.headers(&Method::POST, &target, body, 126);
    let mut stream = fixture.connect(&Method::POST, &target, &headers, body.len());
    stream.write_all(body).unwrap();
    assert!(HttpFixture::response(stream).starts_with("HTTP/1.1 200"));
    drop(fixture);
    let text = std::fs::read_to_string(path).unwrap();
    assert!(!text.contains("PRIVATE_"));
    assert!(
        !text.contains("\"signature\":")
            && !text.contains("signature-input")
            && !text.contains("content-digest")
    );
    let lines = text
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(lines.len(), 3);
    for (index, line) in lines.iter().enumerate() {
        assert!(Uuid::parse_str(line["request_id"].as_str().unwrap()).is_ok());
        assert!(line["duration_ms"].is_u64());
        let phases = [
            "auth_ms",
            "credential_ms",
            "signature_ms",
            "nonce_ms",
            "handler_ms",
            "catalog_ms",
            "query_ms",
            "encode_ms",
            "queue_ms",
        ];
        let mut expected = phases
            .into_iter()
            .chain([
                "request_id",
                "actor_id",
                "project_id",
                "operation",
                "duration_ms",
                "outcome",
            ])
            .collect::<std::collections::BTreeSet<_>>();
        if index == 2 {
            expected.extend(["item_count", "stored_bytes", "declared_original_bytes"]);
        }
        assert_eq!(
            line.as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<std::collections::BTreeSet<_>>(),
            expected,
            "request log must contain only the documented fields"
        );
        for field in phases {
            assert!(
                line[field].as_f64().is_some_and(|ms| ms >= 0.0),
                "{field}: {line}"
            );
            let micros = line[field].as_f64().unwrap() * 1000.0;
            assert!((micros - micros.round()).abs() < 1e-6, "{field}: {line}");
        }
    }
    assert_eq!(lines[0]["actor_id"], "owner");
    assert_eq!(lines[0]["project_id"], project.to_string());
    assert_eq!(lines[0]["operation"], "task_create");
    assert_eq!(lines[0]["outcome"], "http_400");
    assert!(lines[0]["auth_ms"].as_f64().unwrap() > 0.0);
    assert!(lines[0]["nonce_ms"].as_f64().unwrap() > 0.0);
    assert!(lines[0]["encode_ms"].as_f64().unwrap() > 0.0);
    assert!(lines[1]["actor_id"].is_null());
    assert_eq!(lines[1]["outcome"], "http_401");
    assert!(lines[1]["auth_ms"].as_f64().unwrap() > 0.0);
    assert_eq!(lines[1]["nonce_ms"], 0.0);
    assert_eq!(lines[1]["handler_ms"], 0.0);
    assert_eq!(lines[2]["operation"], "attachment_list");
    assert_eq!(lines[2]["item_count"], 0);
    for field in [
        "auth_ms",
        "credential_ms",
        "signature_ms",
        "nonce_ms",
        "handler_ms",
        "catalog_ms",
        "query_ms",
        "encode_ms",
        "queue_ms",
    ] {
        assert!(lines[2][field].as_f64().unwrap() > 0.0, "{field}");
    }
    assert!(lines[2]["handler_ms"].as_f64().unwrap() >= lines[2]["query_ms"].as_f64().unwrap());
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn internal_http_requires_authentication_and_consumes_nonce_before_body_failure() {
    let fixture = HttpFixture::new();
    let unsigned =
        HttpFixture::response(fixture.connect(&Method::GET, "/v1/info", &Default::default(), 0));
    assert!(unsigned.starts_with("HTTP/1.1 401"));
    let headers = fixture.headers(&Method::GET, "/v1/info", b"", 81);
    let valid = HttpFixture::response(fixture.connect(&Method::GET, "/v1/info", &headers, 0));
    assert!(valid.starts_with("HTTP/1.1 200"), "{valid}");
    assert!(valid.contains(&fixture.signer.server_id.to_string()));
    assert!(valid.contains("\"ready\":true"));
    let replay = HttpFixture::response(fixture.connect(&Method::GET, "/v1/info", &headers, 0));
    assert!(replay.starts_with("HTTP/1.1 401"));
    let headers = fixture.headers(&Method::GET, "/v1/info", b"good", 82);
    let mut stream = fixture.connect(&Method::GET, "/v1/info", &headers, 4);
    std::io::Write::write_all(&mut stream, b"evil").unwrap();
    let mismatch = HttpFixture::response(stream);
    assert!(mismatch.starts_with("HTTP/1.1 401"));
    let consumed = HttpFixture::response(fixture.connect(&Method::GET, "/v1/info", &headers, 0));
    assert!(consumed.starts_with("HTTP/1.1 401"));
    let unknown = HttpFixture::response(fixture.connect(
        &Method::GET,
        "/v1/projects/unknown",
        &Default::default(),
        0,
    ));
    assert!(unknown.starts_with("HTTP/1.1 401"));
    let oversized_headers = fixture.headers(&Method::GET, "/v1/info", b"", 83);
    let oversized = HttpFixture::response(fixture.connect(
        &Method::GET,
        "/v1/info",
        &oversized_headers,
        tasks_cli::server::transport::MAX_BODY_BYTES + 1,
    ));
    // to_bytes bounds streamed bytes; a declared oversized body is rejected
    // before waiting for them by the transport's Content-Length precheck.
    assert!(oversized.starts_with("HTTP/1.1 413"), "{oversized}");
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn http_capacity_is_bounded_and_shutdown_refuses_new_writes() {
    let fixture = HttpFixture::new();
    let mut held = Vec::new();
    for nonce in 90..98 {
        let headers = fixture.headers(&Method::GET, "/v1/info", b"x", nonce);
        held.push(fixture.connect(&Method::GET, "/v1/info", &headers, 1));
    }
    // Observe authentication of all eight without relying on a scheduling sleep.
    let started = std::time::Instant::now();
    let mut connection = fixture.root.schema.connect();
    loop {
        let count: i64 = connection
            .query_one("SELECT count(*) FROM replay_nonces", &[])
            .unwrap()
            .get(0);
        if count == 8 {
            break;
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let headers = fixture.headers(&Method::GET, "/v1/info", b"", 98);
    let capacity = HttpFixture::response(fixture.connect(&Method::GET, "/v1/info", &headers, 0));
    assert!(capacity.starts_with("HTTP/1.1 503"));
    assert!(capacity.contains("capacity"));
    drop(held);
    fixture.state.begin_shutdown();
    let headers = fixture.headers(&Method::POST, "/v1/projects", b"{}", 99);
    let response =
        HttpFixture::response(fixture.connect(&Method::POST, "/v1/projects", &headers, 0));
    assert!(response.starts_with("HTTP/1.1 503"));
    assert!(response.contains("shutting_down"));
}

fn registration() -> Registration {
    Registration {
        public_key: SigningKey::from_bytes(&[7; 32]).verifying_key().to_bytes(),
        actor_id: "owner".into(),
        actor_name: "Owner".into(),
        installation_id: Uuid::new_v4(),
        installation_name: "test machine".into(),
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn server_identity_persists_and_process_ownership_excludes_administration() {
    let root = tempfile::tempdir().unwrap();
    let (schema, config) = support::pg::test_schema(root.path());
    assert!(authority::open(&config).is_err());
    let id = authority::initialize(&config).unwrap();
    let server = schema.open();
    assert!(authority::open(&config).is_err());
    assert!(authority::initialize(&config).is_err());
    assert!(authority::migrate(&config).is_err());
    drop(server);
    assert_eq!(schema.open().server_id(), id);
    drop(schema);
    let other = Schema::new(root.path());
    assert_ne!(other.open().server_id(), id);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn global_replay_capacity_and_real_admin_process_exclusion_are_enforced() {
    let (root, server, signer) = signed_fixture();
    let admin = support::process::command(env!("CARGO_BIN_EXE_tasks-server"))
        .env("TASKS_PG_CONFIG", &root.schema.2)
        .args(["admin", "info"])
        .output()
        .unwrap();
    assert_eq!(admin.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&admin.stderr).contains("holds the PostgreSQL lease"));
    let mut connection = root.schema.connect();
    for _ in 0..16 {
        let credential = server.register(&registration()).unwrap();
        connection
            .execute(
                "INSERT INTO replay_nonces(credential_id,nonce,expires)
            SELECT $1,i::text,1120 FROM generate_series(0,4095) i",
                &[&credential.to_string()],
            )
            .unwrap();
    }
    assert!(matches!(
        server.consume_nonce(signer.credential_id, "new", 1120, 1000),
        Err(ServiceError::Capacity)
    ));
    let uri: Uri = "/v1/info".parse().unwrap();
    let mut headers = signer
        .sign(&Method::GET, &uri, b"", None, 1000, &[6; 32])
        .unwrap();
    headers.insert("signature", HeaderValue::from_static("tasks=:AA==:"));
    assert!(matches!(
        server.authenticate(&Method::GET, &uri, &headers, 1000),
        Err(ServiceError::Unauthorized(_))
    ));
    let count: i64 = connection
        .query_one("SELECT count(*) FROM replay_nonces", &[])
        .unwrap()
        .get(0);
    assert_eq!(count, 65536);
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn opening_damaged_auth_schema_refuses_missing_audit_protection() {
    let root = tempfile::tempdir().unwrap();
    let schema = Schema::new(root.path());
    schema
        .connect()
        .batch_execute("DROP TRIGGER immutable ON admin_events")
        .unwrap();
    assert!(authority::open(&schema.2).is_err());
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn credential_revocation_and_append_only_admin_audit_survive_restart() {
    let root = tempfile::tempdir().unwrap();
    let schema = Schema::new(root.path());
    let server = schema.open();
    let registration = registration();
    let credential = server.register(&registration).unwrap();
    assert_eq!(server.credential(credential).unwrap().actor_id, "owner");
    server.revoke(credential).unwrap();
    assert!(matches!(
        server.credential(credential),
        Err(ServiceError::Unauthorized(_))
    ));
    let replacement = server.register(&registration).unwrap();
    assert_ne!(credential, replacement);
    assert_eq!(
        server.credential(replacement).unwrap().installation_id,
        registration.installation_id
    );
    let mut connection = schema.connect();
    let count: i64 = connection
        .query_one(
            "SELECT count(*) FROM admin_events WHERE os_actor IS NOT NULL",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(count, 4);
    assert!(connection.execute("DELETE FROM admin_events", &[]).is_err());
    assert!(connection
        .execute("UPDATE admin_events SET operation='changed'", &[])
        .is_err());
    drop(connection);
    drop(server);
    assert!(schema.open().credential(credential).is_err());
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn replay_consumption_is_atomic_persistent_and_never_evicts_live_entries() {
    let root = tempfile::tempdir().unwrap();
    let schema = Schema::new(root.path());
    let server = schema.open();
    let credential = server.register(&registration()).unwrap();
    server
        .consume_nonce(credential, "nonce", 1120, 1000)
        .unwrap();
    assert!(matches!(
        server.consume_nonce(credential, "nonce", 1120, 1000),
        Err(ServiceError::Unauthorized(_))
    ));
    drop(server);
    let server = schema.open();
    assert!(server
        .consume_nonce(credential, "nonce", 1120, 1000)
        .is_err());
    schema
        .connect()
        .execute(
            "INSERT INTO replay_nonces(credential_id,nonce,expires)
        SELECT $1,'n'||i,1120 FROM generate_series(1,4095) i",
            &[&credential.to_string()],
        )
        .unwrap();
    assert!(matches!(
        server.consume_nonce(credential, "over-capacity", 1120, 1000),
        Err(ServiceError::Capacity)
    ));
    assert!(server
        .consume_nonce(credential, "nonce", 1120, 1000)
        .is_err());
    // At the inclusive skew boundary old entries must still be retained.
    assert!(matches!(
        server.consume_nonce(credential, "boundary", 1270, 1150),
        Err(ServiceError::Capacity)
    ));
    server
        .consume_nonce(credential, "after-expiry", 1271, 1151)
        .unwrap();
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn replay_usage_tracks_expiration_reuse_rollbacks_and_detects_drift() {
    let root = tempfile::tempdir().unwrap();
    let mut schema = Schema::new(root.path());
    let server = schema.open();
    let first = server.register(&registration()).unwrap();
    let second = server.register(&registration()).unwrap();
    let usage = |db: &mut postgres::Client| {
        db.query(
            "SELECT coalesce(u.entries,0),coalesce(n.actual,0) FROM replay_usage u FULL JOIN
            (SELECT credential_id, count(*) actual FROM replay_nonces GROUP BY credential_id) n
            USING(credential_id) ORDER BY credential_id",
            &[],
        )
        .unwrap()
        .iter()
        .map(|row| {
            let count = row.get::<_, i64>(0);
            assert_eq!(count, row.get::<_, i64>(1), "replay accounting diverged");
            count
        })
        .sum::<i64>()
    };
    server.consume_nonce(first, "same", 1120, 1000).unwrap();
    server.consume_nonce(first, "expire", 1120, 1000).unwrap();
    server.consume_nonce(second, "same", 1121, 1001).unwrap();
    assert_eq!(usage(&mut schema.0), 3);
    schema
        .0
        .batch_execute("BEGIN; DELETE FROM replay_nonces")
        .unwrap();
    assert_eq!(usage(&mut schema.0), 0);
    schema.0.batch_execute("ROLLBACK").unwrap();
    assert_eq!(usage(&mut schema.0), 3);
    // Expiration is strict. Reusing the expired nonce updates its row while
    // deleting the other expired nonce, and preserves the other credential.
    assert!(matches!(
        server.consume_nonce(first, "same", 1270, 1150),
        Err(ServiceError::Unauthorized(_))
    ));
    server.consume_nonce(first, "same", 1271, 1151).unwrap();
    assert_eq!(usage(&mut schema.0), 2);
    assert!(matches!(
        server.consume_nonce(second, "same", 1271, 1151),
        Err(ServiceError::Unauthorized(_))
    ));
    server.consume_nonce(first, "new", 1272, 1152).unwrap();
    assert_eq!(usage(&mut schema.0), 2);
    drop(server);
    drop(schema.open());
    schema
        .0
        .batch_execute("ALTER TABLE replay_nonces DISABLE TRIGGER count_replay_additions")
        .unwrap();
    assert!(authority::open(&schema.2).is_err());
    schema
        .0
        .batch_execute(
            "ALTER TABLE replay_nonces ENABLE TRIGGER count_replay_additions;
        UPDATE replay_usage SET entries=entries+1",
        )
        .unwrap();
    assert!(authority::open(&schema.2).is_err());
    assert!(authority::migrate(&schema.2).is_err());
}
