#![cfg(feature = "server")]
mod support;

use ed25519_dalek::SigningKey;
use http::{Method, Uri};
use std::{
    io::{Read, Write},
    process::Child,
    time::{Duration, Instant},
};
use tasks_cli::server::{signatures::SigningIdentity, Registration, ServiceError};
use uuid::Uuid;

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn committed_nonces_survive_server_kill() {
    let root = tempfile::tempdir().unwrap();
    let mut schema = support::pg::Schema::new(root.path());
    let server = schema.open();
    let key = SigningKey::from_bytes(&[41; 32]);
    let credential = server
        .register(&Registration {
            public_key: key.verifying_key().to_bytes(),
            actor_id: "fixture".into(),
            actor_name: "Fixture".into(),
            installation_id: Uuid::new_v4(),
            installation_name: "Fixture".into(),
        })
        .unwrap();
    let signer = SigningIdentity {
        credential_id: credential,
        server_id: server.server_id(),
        key,
    };
    drop(server);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let mut process = Process(
        support::process::command(env!("CARGO_BIN_EXE_tasks-server"))
            .env("TASKS_PG_CONFIG", &schema.2)
            .args(["serve", "--listen", &address.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::fs::File::create(root.path().join("server.log")).unwrap())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::net::TcpStream::connect(address).is_err() {
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "server startup failed"
        );
        assert!(Instant::now() < deadline, "server startup deadline");
        std::thread::sleep(Duration::from_millis(10));
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let uri: Uri = "/v1/info".parse().unwrap();
    let mut signed = Vec::new();
    for nonce in [1, 2] {
        let headers = signer
            .sign(&Method::GET, &uri, b"", None, now, &[nonce; 32])
            .unwrap();
        let mut stream = std::net::TcpStream::connect(address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(stream, "GET /v1/info HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\n").unwrap();
        for (name, value) in &headers {
            write!(stream, "{name}: {}\r\n", value.to_str().unwrap()).unwrap();
        }
        write!(stream, "\r\n").unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        let n: i64 = schema
            .0
            .query_one("SELECT count(*) FROM replay_nonces", &[])
            .unwrap()
            .get(0);
        assert_eq!(n, i64::from(nonce));
        signed.push(headers);
    }
    // Even an unknown project consumes the signed request nonce.
    let project_uri: Uri = format!("/v1/projects/{}/tasks/1/attachments/1", Uuid::new_v4())
        .parse()
        .unwrap();
    let headers = signer
        .sign(&Method::GET, &project_uri, b"", None, now, &[4; 32])
        .unwrap();
    let mut stream = std::net::TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET {project_uri} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n"
    )
    .unwrap();
    for (name, value) in &headers {
        write!(stream, "{name}: {}\r\n", value.to_str().unwrap()).unwrap();
    }
    write!(stream, "\r\n").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(
        response.starts_with("HTTP/1.1 404"),
        "an admitted request for an unknown project must reach the catalog: {response}"
    );
    // A completed request must not pin the authority's transaction snapshot.
    let idle: i64 = schema
        .0
        .query_one(
            "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database()
        AND usename=current_user AND state='idle in transaction'",
            &[],
        )
        .unwrap()
        .get(0);
    assert_eq!(idle, 0);
    let headers = signer
        .sign(&Method::GET, &uri, b"", None, now, &[3; 32])
        .unwrap();
    let mut stream = std::net::TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET /v1/info HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 0\r\n"
    )
    .unwrap();
    for (name, value) in &headers {
        write!(stream, "{name}: {}\r\n", value.to_str().unwrap()).unwrap();
    }
    write!(stream, "\r\n").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    signed.push(headers);
    // Kill the process with no graceful shutdown. Nonce admission is already durable.
    process.0.kill().unwrap();
    process.0.wait().unwrap();
    let recovered = schema.open();
    for headers in &signed {
        assert!(matches!(
            recovered.authenticate(&Method::GET, &uri, headers, now),
            Err(ServiceError::Unauthorized(_))
        ));
    }
    let count: i64 = schema
        .0
        .query_one("SELECT count(*) FROM replay_nonces", &[])
        .unwrap()
        .get(0);
    assert_eq!(count, 4);
}
