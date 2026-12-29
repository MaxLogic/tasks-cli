#![cfg(feature = "server")]
mod support;
use serde_json::json;
use uuid::Uuid;

mod api_routes {
    use super::*;
    use std::sync::{Arc, Mutex};
    type Root = Arc<Mutex<support::Database>>;

    fn connect(root: &Root) -> postgres::Client {
        root.lock().unwrap().schema.connect()
    }

    fn count(root: &Root, sql: &str) -> i64 {
        connect(root).query_one(sql, &[]).unwrap().get(0)
    }
    use axum::http::{Method, Uri};
    use ed25519_dalek::SigningKey;
    use tasks_cli::server::{api, signatures::SigningIdentity, OwnedServer, Registration};

    struct ApiFixture {
        server: OwnedServer,
        signer: SigningIdentity,
        root: Root,
    }
    impl ApiFixture {
        fn new() -> Self {
            let root = Arc::new(Mutex::new(support::Database::new()));
            let server = root.lock().unwrap().schema.open();
            let key = SigningKey::from_bytes(&[14; 32]);
            let id = server
                .register(&Registration {
                    public_key: key.verifying_key().to_bytes(),
                    actor_id: "registered-owner".into(),
                    actor_name: "Owner".into(),
                    installation_id: Uuid::new_v4(),
                    installation_name: "machine".into(),
                })
                .unwrap();
            let signer = SigningIdentity {
                server_id: server.server_id(),
                credential_id: id,
                key,
            };
            Self {
                root,
                server,
                signer,
            }
        }
        fn request(
            &self,
            method: Method,
            path: &str,
            body: serde_json::Value,
            key: Option<Uuid>,
        ) -> tasks_cli::server::receipts::ReceiptResponse {
            let uri: Uri = path.parse().unwrap();
            let bytes = if method == Method::GET {
                vec![]
            } else {
                serde_json::to_vec(&body).unwrap()
            };
            let headers = self.signer.sign_now(&method, &uri, &bytes, key).unwrap();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64;
            let auth = self
                .server
                .authenticate(&method, &uri, &headers, now)
                .unwrap();
            auth.check_body(&bytes).unwrap();
            api::handle(&self.server, &auth, &method, &uri, &bytes).unwrap()
        }
        fn create(&self, project: Uuid) -> tasks_cli::server::receipts::ReceiptResponse {
            self.request(
                Method::POST,
                "/v1/projects",
                json!({"project_id":project,"name":"Synthetic project","project_key":"FIX"}),
                Some(Uuid::new_v4()),
            )
        }
    }

    #[test]
    #[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
    fn receipt_identity_and_route_conflicts_do_not_replay_or_write() {
        let mut f = ApiFixture::new();
        let project = Uuid::new_v4();
        assert_eq!(f.create(project).status, 200);
        let path = format!("/v1/projects/{project}/tasks");
        let body = json!({"title":"only once","body":"original"});
        let id = Some(Uuid::new_v4());
        let original_id = f.signer.credential_id;
        let original = f.server.credential(original_id).unwrap();
        let saved = f.request(Method::POST, &path, body.clone(), id);
        assert_eq!(saved.status, 200);

        let mut actor = original.clone();
        actor.actor_id = "another-owner".into();
        let mut installation = original;
        installation.installation_id = Uuid::new_v4();
        // Keep the signed payload identical. Vary one field of the receipt
        // identity at a time, then show that the real owner can still replay.
        for (credential, method, route) in [
            (
                f.server.register(&actor).unwrap(),
                Method::POST,
                path.clone(),
            ),
            (
                f.server.register(&installation).unwrap(),
                Method::POST,
                path.clone(),
            ),
            (original_id, Method::PATCH, format!("{path}/1")),
        ] {
            f.signer.credential_id = credential;
            let response = f.request(method, &route, body.clone(), id);
            assert_eq!(response.status, 409);
            assert_eq!(response.body["error"]["code"], "idempotency_conflict");
            assert!(response.receipt.is_none());
        }
        f.signer.credential_id = original_id;
        assert_eq!(f.request(Method::POST, &path, body, id), saved);
        assert_eq!(count(&f.root, "SELECT count(*) FROM tasks"), 1);
        assert_eq!(count(&f.root, "SELECT count(*) FROM events"), 1);
        assert_eq!(count(&f.root, "SELECT count(*) FROM mutation_receipts"), 2);
    }

    #[test]
    #[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
    fn catalog_reads_refresh_after_publication_across_workers() {
        let f = ApiFixture::new();
        let project = Uuid::new_v4();
        let path = format!("/v1/projects/{project}/query");
        let read = || f.request(Method::POST, &path, json!({"operation":"rules"}), None);
        assert_eq!(read().status, 404);
        assert_eq!(f.create(project).status, 200);
        let expected = read();
        assert_eq!(expected.status, 200);
        // All workers must see the published project immediately after commit.
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let read = &read;
                let expected = &expected;
                scope.spawn(move || {
                    for _ in 0..4 {
                        assert_eq!(&read(), expected);
                    }
                });
            }
        });
    }

    #[test]
    #[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
    fn attachment_viewer_operations_require_the_remote_attachment_capability() {
        let f = ApiFixture::new();
        let info = f.request(Method::GET, "/v1/info", json!(null), None);
        assert_eq!(info.status, 200);
        let capability = info.body["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "attachments-v1");
        let viewer = f.request(Method::GET, "/v1/viewer/info", json!(null), None);
        assert_eq!(viewer.status, 200);
        let operations = viewer.body["output"]["data"]["operations"]
            .as_array()
            .unwrap();
        for operation in [
            "attachment-add",
            "attachment-get",
            "attachment-detach",
            "attachment-clipboard",
        ] {
            assert_eq!(
                operations.iter().any(|item| item == operation),
                capability,
                "{operation} must reflect attachments-v1 availability"
            );
        }
        assert!(capability);
    }

    #[test]
    #[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
    fn unknown_project_refusal_has_a_durable_receipt_even_after_later_creation() {
        let f = ApiFixture::new();
        let project = Uuid::new_v4();
        let key = Uuid::new_v4();
        let route = format!("/v1/projects/{project}/tasks");
        let body = json!({"title":"must never be created","body":"body","status":"todo","deps":[],"labels":[]});
        let refusal = f.request(Method::POST, &route, body.clone(), Some(key));
        assert_eq!(refusal.status, 404);
        assert!(
            refusal.receipt.is_some(),
            "terminal refusal needs request identity"
        );
        let created = f.request(
            Method::POST,
            "/v1/projects",
            json!({"project_id":project,"name":"later","project_key":"LATER"}),
            Some(Uuid::new_v4()),
        );
        assert_eq!(created.status, 200);
        assert_eq!(f.request(Method::POST, &route, body, Some(key)), refusal);
        assert_eq!(count(&f.root, "SELECT count(*) FROM tasks"), 0);
    }

    #[test]
    #[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
    fn large_project_history_is_refused_before_deserializing_snapshots() {
        let f = ApiFixture::new();
        let project = Uuid::new_v4();
        assert_eq!(f.create(project).status, 200);
        connect(&f.root)
            .execute(
                "INSERT INTO metadata_events VALUES($1,2,'import',1,$2,'{}')",
                &[
                    &project.to_string(),
                    &serde_json::to_string(&"x".repeat(5 * 1024 * 1024)).unwrap(),
                ],
            )
            .unwrap();
        let reply = f.request(
            Method::POST,
            &format!("/v1/projects/{project}/query"),
            json!({"operation":"project_history","limit":10}),
            None,
        );
        assert_eq!(reply.status, 413);
        assert_eq!(reply.body["error"]["code"], "response_limit");
        let first = f.request(
            Method::POST,
            &format!("/v1/projects/{project}/query"),
            json!({"operation":"project_history","limit":1}),
            None,
        );
        assert_eq!(first.status, 200);
        assert_eq!(first.body["output"]["data"]["has_more"], true);
        assert_eq!(
            first.body["output"]["data"]["items"][0]["operation"],
            "create"
        );
    }

    #[test]
    #[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
    fn typed_reads_writes_errors_and_authoritative_attribution() {
        let f = ApiFixture::new();
        let project = Uuid::new_v4();
        assert_eq!(f.create(project).status, 200);
        let path = format!("/v1/projects/{project}/tasks");
        let key = Uuid::new_v4();
        let attribution = tasks_cli::model::Attribution {
            actor_id: Some("forged".into()),
            ..Default::default()
        };
        let payload = json!({"title":"created","body":"complete Ω\r\nbody","status":"todo","attribution":attribution});
        let result = f.request(Method::POST, &path, payload.clone(), Some(key));
        assert_eq!(result.status, 200);
        assert_eq!(result.body["output"]["data"]["display_id"], "FIX-001");
        assert_eq!(f.request(Method::POST, &path, payload, Some(key)), result);
        let result = f.request(
            Method::POST,
            &format!("/v1/projects/{project}/query"),
            json!({"operation":"show","ids":["FIX-001"],"rules":true}),
            None,
        );
        assert_eq!(result.status, 200);
        assert_eq!(result.body["output"]["data"]["body"], "complete Ω\r\nbody");
        let update = format!("{path}/1");
        assert_eq!(
            f.request(
                Method::PATCH,
                &update,
                json!({"task_ref":"FIX-001","expect_version":1,"changes":{"title":"new"}}),
                Some(Uuid::new_v4())
            )
            .status,
            200
        );
        let conflict = f.request(
            Method::PATCH,
            &update,
            json!({"task_ref":"FIX-001","expect_version":1,"changes":{"title":"stale"}}),
            Some(Uuid::new_v4()),
        );
        assert_eq!(conflict.status, 409);
        assert_eq!(
            conflict.body["error"]["conflict"],
            json!({"expected":1,"current":2})
        );
        let actor:String=connect(&f.root).query_one("SELECT attribution_json::jsonb->>'actor_id' FROM events WHERE project_id=$1 AND event_id=1",&[&project.to_string()]).unwrap().get(0);
        assert_eq!(actor, "registered-owner");
        for body in [
            json!({"operation":"execute","sql":"DELETE FROM tasks"}),
            json!({"operation":"list","limit":101}),
            json!({"operation":"show","ids":["1"],"unknown":true}),
        ] {
            assert_eq!(
                f.request(
                    Method::POST,
                    &format!("/v1/projects/{project}/query"),
                    body,
                    None
                )
                .status,
                400
            );
        }
        assert_eq!(
            f.request(
                Method::POST,
                &format!("/v1/projects/{}/query", Uuid::new_v4()),
                json!({"operation":"list"}),
                None
            )
            .status,
            404
        );
    }

    #[test]
    #[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
    fn catalog_publish_failure_rolls_back_creation_and_receipt_before_retry() {
        let f = ApiFixture::new();
        let project = Uuid::new_v4();
        let key = Uuid::new_v4();
        let mut db = connect(&f.root);
        db.batch_execute("CREATE TRIGGER catalog_fault BEFORE INSERT ON projects FOR EACH ROW EXECUTE FUNCTION reject_edit()").unwrap();
        let uri: Uri = "/v1/projects".parse().unwrap();
        let body = serde_json::to_vec(
            &json!({"project_id":project,"name":"original","project_key":"FIX"}),
        )
        .unwrap();
        let headers = f
            .signer
            .sign_now(&Method::POST, &uri, &body, Some(key))
            .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let auth = f
            .server
            .authenticate(&Method::POST, &uri, &headers, now)
            .unwrap();
        assert!(api::handle(&f.server, &auth, &Method::POST, &uri, &body).is_err());
        for sql in [
            "SELECT count(*) FROM project",
            "SELECT count(*) FROM metadata_events",
            "SELECT count(*) FROM mutation_receipts",
        ] {
            assert_eq!(count(&f.root, sql), 0, "{sql}");
        }
        db.batch_execute("DROP TRIGGER catalog_fault ON projects")
            .unwrap();
        let repaired = f.request(
            Method::POST,
            "/v1/projects",
            json!({"project_id":project,"name":"original","project_key":"FIX"}),
            Some(key),
        );
        assert_eq!(repaired.status, 200);
        assert_eq!(
            count(
                &f.root,
                "SELECT count(*) FROM metadata_events WHERE operation='create'"
            ),
            1
        );
        assert_eq!(f.create(project).status, 409);
        let catalog = f.request(Method::GET, "/v1/projects", json!(null), None);
        assert_eq!(catalog.body["items"].as_array().unwrap().len(), 1);
        assert_eq!(catalog.body["items"][0]["name"], "original");
    }

    #[test]
    #[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
    fn rules_keys_exports_validation_refusals_and_catalog_pagination() {
        let f = ApiFixture::new();
        let project = Uuid::new_v4();
        f.create(project);
        let rules = format!("/v1/projects/{project}/rules");
        let key = Uuid::new_v4();
        let body = json!({"body":"exact rules Ω\r\n","expect_version":1});
        let saved = f.request(Method::PUT, &rules, body.clone(), Some(key));
        assert_eq!(saved.status, 200);
        assert_eq!(f.request(Method::PUT, &rules, body, Some(key)), saved);
        assert_eq!(
            f.request(
                Method::PUT,
                &rules,
                json!({"body":"stale","expect_version":1}),
                Some(Uuid::new_v4())
            )
            .status,
            409
        );
        let query = format!("/v1/projects/{project}/query");
        let saved = f.request(Method::POST, &query, json!({"operation":"rules"}), None);
        assert_eq!(saved.body["output"]["data"]["body"], "exact rules Ω\r\n");
        let second = Uuid::new_v4();
        assert_eq!(
            f.request(
                Method::POST,
                "/v1/projects",
                json!({"project_id":second,"name":"Second","project_key":"OTHER"}),
                Some(Uuid::new_v4())
            )
            .status,
            200
        );
        let setkey = format!("/v1/projects/{project}/key");
        let refused_key = Uuid::new_v4();
        let request = json!({"project_key":"OTHER"});
        let refusal = f.request(Method::PUT, &setkey, request.clone(), Some(refused_key));
        assert_eq!(refusal.status, 409);
        assert_eq!(
            f.request(
                Method::PUT,
                &format!("/v1/projects/{second}/key"),
                json!({"project_key":"NEWKEY"}),
                Some(Uuid::new_v4())
            )
            .status,
            200
        );
        assert_eq!(
            f.request(Method::PUT, &setkey, request, Some(refused_key)),
            refusal,
            "a collision refusal must not become a later key change"
        );
        assert_eq!(
            f.request(
                Method::PUT,
                &setkey,
                json!({"project_key":"CHANGED"}),
                Some(Uuid::new_v4())
            )
            .status,
            400
        );
        assert_eq!(
            f.request(
                Method::PUT,
                &setkey,
                json!({"project_key":"MINE"}),
                Some(Uuid::new_v4())
            )
            .status,
            200
        );
        let invalid = Uuid::new_v4();
        let path = format!("/v1/projects/{project}/tasks");
        let payload = json!({"title":"", "body":""});
        let refused = f.request(Method::POST, &path, payload.clone(), Some(invalid));
        assert_eq!(refused.status, 400);
        assert_eq!(
            f.request(Method::POST, &path, payload, Some(invalid)),
            refused
        );
        // Export is exercised through the streaming HTTP transport in remote_https.
        let page = f.request(Method::GET, "/v1/projects?limit=1", json!(null), None);
        assert_eq!(page.body["has_more"], true);
        let cursor = page.body["next_after"].as_str().unwrap();
        let next = f.request(
            Method::GET,
            &format!("/v1/projects?limit=1&after={cursor}"),
            json!(null),
            None,
        );
        assert_eq!(next.body["has_more"], false);
        assert_ne!(
            page.body["items"][0]["project_id"],
            next.body["items"][0]["project_id"]
        );
        assert!(
            f.request(Method::GET, "/v1/projects?limit=101", json!(null), None)
                .status
                == 400
        );
    }

    #[test]
    #[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
    fn competing_project_creations_publish_one_creation_and_one_conflict_receipt() {
        let f = ApiFixture::new();
        let project = Uuid::new_v4();
        let replies = std::thread::scope(|scope| {
            let handles = (0..2)
                .map(|_| scope.spawn(|| f.create(project)))
                .collect::<Vec<_>>();
            handles
                .into_iter()
                .map(|h| h.join().unwrap().status)
                .collect::<Vec<_>>()
        });
        assert_eq!(replies.iter().filter(|&&s| s == 200).count(), 1);
        assert_eq!(replies.iter().filter(|&&s| s == 409).count(), 1);
        assert_eq!(count(&f.root, "SELECT count(*) FROM metadata_events"), 1);
        assert_eq!(count(&f.root, "SELECT count(*) FROM mutation_receipts"), 2);
    }

    struct HttpFixture {
        signer: SigningIdentity,
        state: tasks_cli::server::transport::ServiceState,
        address: std::net::SocketAddr,
        _backend: support::https::HttpBackend,
        root: Root,
    }
    impl HttpFixture {
        fn start(fixture: ApiFixture) -> Self {
            let ApiFixture {
                server,
                signer,
                root,
            } = fixture;
            let state = tasks_cli::server::transport::ServiceState::new(server);
            let backend = support::https::HttpBackend::new(state.clone());
            Self {
                signer,
                state,
                address: backend.address,
                _backend: backend,
                root,
            }
        }
        fn restart(self) -> ApiFixture {
            let Self {
                root,
                signer,
                state,
                _backend,
                ..
            } = self;
            drop(_backend);
            drop(state);
            let server = root.lock().unwrap().schema.open();
            ApiFixture {
                root,
                signer,
                server,
            }
        }
        fn begin(
            &self,
            method: Method,
            path: &str,
            body: &[u8],
            key: Option<Uuid>,
        ) -> std::net::TcpStream {
            self.begin_with_length(method, path, body, key, body.len())
        }
        fn begin_with_length(
            &self,
            method: Method,
            path: &str,
            body: &[u8],
            key: Option<Uuid>,
            declared: usize,
        ) -> std::net::TcpStream {
            use std::io::Write;
            let uri: Uri = path.parse().unwrap();
            let headers = self.signer.sign_now(&method, &uri, body, key).unwrap();
            let mut socket = std::net::TcpStream::connect(self.address).unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(8)))
                .unwrap();
            socket
                .set_write_timeout(Some(std::time::Duration::from_secs(8)))
                .unwrap();
            write!(socket,"{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {declared}\r\n").unwrap();
            for (name, value) in &headers {
                write!(socket, "{name}: {}\r\n", value.to_str().unwrap()).unwrap();
            }
            socket.write_all(b"\r\n").unwrap();
            if declared == body.len() {
                socket.write_all(body).unwrap();
            }
            socket
        }
        fn reply(mut socket: std::net::TcpStream) -> (u16, serde_json::Value) {
            use std::io::Read;
            let mut bytes = Vec::new();
            socket.read_to_end(&mut bytes).unwrap();
            let text = String::from_utf8(bytes).unwrap();
            let (head, body) = text.split_once("\r\n\r\n").unwrap();
            (
                head.split_whitespace().nth(1).unwrap().parse().unwrap(),
                serde_json::from_str(body).unwrap(),
            )
        }
        fn admitted(&self, before: i64) {
            let start = std::time::Instant::now();
            let mut connection = connect(&self.root);
            loop {
                let count: i64 = connection
                    .query_one("SELECT count(*) FROM replay_nonces", &[])
                    .unwrap()
                    .get(0);
                if count > before {
                    return;
                }
                assert!(
                    start.elapsed() < std::time::Duration::from_secs(3),
                    "HTTP request was not admitted"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    #[test]
    #[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
    fn http_lost_acknowledgement_reconciles_once_and_admitted_write_finishes_during_shutdown() {
        let f = ApiFixture::new();
        let project = Uuid::new_v4();
        f.create(project);
        let http = HttpFixture::start(f);
        let mut db = connect(&http.root);
        db.batch_execute("BEGIN; SELECT * FROM project FOR UPDATE")
            .unwrap();
        let key = Uuid::new_v4();
        let body = serde_json::to_vec(&json!({"title":"one admitted write","body":""})).unwrap();
        let path = format!("/v1/projects/{project}/tasks");
        let socket = http.begin(Method::POST, &path, &body, Some(key));
        http.admitted(1);
        // Admission already passed both shutdown checks before nonce consumption.
        http.state.begin_shutdown();
        assert_eq!(
            HttpFixture::reply(http.begin(Method::POST, &path, &body, Some(Uuid::new_v4()))).0,
            503
        );
        db.batch_execute("COMMIT").unwrap();
        drop(db);
        let acknowledged = HttpFixture::reply(socket);
        assert_eq!(acknowledged.0, 200);
        // Discard the successful acknowledgement. A read cannot prove the
        // original request outcome; reconciliation must use its receipt.
        drop(acknowledged);
        let f = http.restart();
        let replay = f.request(
            Method::POST,
            &path,
            serde_json::from_slice(&body).unwrap(),
            Some(key),
        );
        assert_eq!(replay.status, 200);
        assert_eq!(
            count(
                &f.root,
                "SELECT count(*) FROM events WHERE entity_type='task'"
            ),
            1
        );
    }

    #[test]
    #[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
    fn http_oversized_query_is_rejected_before_application_parsing() {
        let f = ApiFixture::new();
        let project = Uuid::new_v4();
        f.create(project);
        let http = HttpFixture::start(f);
        let socket = http.begin_with_length(
            Method::POST,
            &format!("/v1/projects/{project}/query"),
            b"",
            None,
            tasks_cli::server::transport::MAX_BODY_BYTES + 1,
        );
        assert_eq!(HttpFixture::reply(socket).0, 413);
    }

    #[test]
    #[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
    fn disconnected_admitted_http_write_reconciles_to_exactly_one_mutation() {
        let f = ApiFixture::new();
        let project = Uuid::new_v4();
        f.create(project);
        let http = HttpFixture::start(f);
        let mut db = connect(&http.root);
        db.batch_execute("BEGIN; SELECT * FROM project FOR UPDATE")
            .unwrap();
        let key = Uuid::new_v4();
        let path = format!("/v1/projects/{project}/tasks");
        let payload = json!({"title":"lost HTTP response","body":""});
        let socket = http.begin(
            Method::POST,
            &path,
            &serde_json::to_vec(&payload).unwrap(),
            Some(key),
        );
        http.admitted(1);
        drop(socket);
        db.batch_execute("COMMIT").unwrap();
        drop(db);
        let f = http.restart();
        let result = f.request(Method::POST, &path, payload.clone(), Some(key));
        assert_eq!(result.status, 200);
        assert_eq!(f.request(Method::POST, &path, payload, Some(key)), result);
        assert_eq!(count(&f.root, "SELECT count(*) FROM tasks"), 1);
        assert_eq!(
            count(
                &f.root,
                "SELECT count(*) FROM events WHERE entity_type='task'"
            ),
            1
        );
    }

    #[test]
    #[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
    fn valid_uuid_creation_refusals_are_durable_without_publishing_a_project() {
        let f = ApiFixture::new();
        let project = Uuid::new_v4();
        let key = Uuid::new_v4();
        let payload = json!({"project_id":project,"name":"","project_key":"FIX"});
        let refusal = f.request(Method::POST, "/v1/projects", payload.clone(), Some(key));
        assert_eq!(refusal.status, 400);
        assert_eq!(count(&f.root, "SELECT count(*) FROM project"), 1);
        assert_eq!(count(&f.root, "SELECT count(*) FROM projects"), 0);
        assert_eq!(count(&f.root, "SELECT count(*) FROM mutation_receipts"), 1);
        assert_eq!(count(&f.root, "SELECT count(*) FROM metadata_events"), 0);
        assert_eq!(
            f.request(Method::POST, "/v1/projects", payload, Some(key)),
            refusal
        );
        assert_eq!(
            f.request(
                Method::POST,
                "/v1/projects",
                json!({"project_id":project,"name":"changed"}),
                Some(key)
            )
            .status,
            409
        );
        assert!(f
            .request(Method::GET, "/v1/projects", json!(null), None)
            .body["items"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    #[ignore = "requires TASKS_TEST_PG_CONFIG for a dedicated PostgreSQL 19 test database"]
    fn large_show_is_refused_with_a_split_request_error_before_loading_bodies() {
        let f = ApiFixture::new();
        let project = Uuid::new_v4();
        f.create(project);
        connect(&f.root)
            .execute(
                "INSERT INTO tasks SELECT $1,n,'large-'||n,$2,'todo',1,1,1,'P2'
            FROM generate_series(1,5) n",
                &[&project.to_string(), &"x".repeat(1_048_576).as_bytes()],
            )
            .unwrap();
        let result = f.request(
            Method::POST,
            &format!("/v1/projects/{project}/query"),
            json!({"operation":"show","ids":["1","2","3","4","5"]}),
            None,
        );
        assert_eq!(result.status, 413);
        assert!(result.body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Split"));
        let result = f.request(
            Method::POST,
            &format!("/v1/projects/{project}/query"),
            json!({"operation":"show","ids":["1"]}),
            None,
        );
        assert_eq!(result.status, 200);
        assert_eq!(
            result.body["output"]["data"]["body"]
                .as_str()
                .unwrap()
                .len(),
            1_048_576
        );
    }
}
