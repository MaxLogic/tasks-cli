#![cfg(feature = "server")]

use std::sync::{Arc, Barrier};
mod support;
use tasks_cli::server::{Registration, ServiceError};
use uuid::Uuid;

#[test]
#[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
fn concurrent_nonce_admission_releases_transactions_and_observes_revocation() {
    let root = tempfile::tempdir().unwrap();
    let schema = support::pg::Schema::new(root.path());
    let server = Arc::new(schema.open());
    let registration = Registration {
        public_key: ed25519_dalek::SigningKey::from_bytes(&[73; 32])
            .verifying_key()
            .to_bytes(),
        actor_id: "fixture".into(),
        actor_name: "Fixture".into(),
        installation_id: Uuid::new_v4(),
        installation_name: "Fixture".into(),
    };
    let credential = server.register(&registration).unwrap();
    let barrier = Arc::new(Barrier::new(8));
    let workers: Vec<_> = (0..8)
        .map(|worker| {
            let server = Arc::clone(&server);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                let admitted = match server.consume_nonce(credential, "shared", 1120, 1000) {
                    Ok(()) => true,
                    Err(ServiceError::Unauthorized(_)) => false,
                    other => panic!("unexpected admission result: {other:?}"),
                };
                for nonce in 0..16 {
                    server
                        .consume_nonce(credential, &format!("{worker}-{nonce}"), 1120, 1000)
                        .unwrap();
                }
                admitted
            })
        })
        .collect();
    let admitted = workers
        .into_iter()
        .map(|worker| usize::from(worker.join().unwrap()))
        .sum::<usize>();
    assert_eq!(admitted, 1);

    let mut connection = schema.connect();
    let count: i64 = connection
        .query_one("SELECT count(*) FROM replay_nonces", &[])
        .unwrap()
        .get(0);
    assert_eq!(count, 129);
    connection
        .batch_execute("BEGIN; LOCK TABLE replay_nonces IN ACCESS EXCLUSIVE MODE NOWAIT; ROLLBACK")
        .unwrap();
    // Revocation must be visible to subsequent admissions.
    server.revoke(credential).unwrap();
    assert!(matches!(
        server.consume_nonce(credential, "revoked", 1120, 1000),
        Err(ServiceError::Unauthorized(_))
    ));
    let replacement = server.register(&registration).unwrap();
    server
        .consume_nonce(replacement, "replacement", 1120, 1000)
        .unwrap();
    drop(connection);
    drop(server);
    let recovered = schema.open();
    assert!(matches!(
        recovered.consume_nonce(replacement, "replacement", 1120, 1000),
        Err(ServiceError::Unauthorized(_))
    ));
}
