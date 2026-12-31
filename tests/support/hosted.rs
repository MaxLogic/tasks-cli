//! Loopback HTTPS authority with explicitly enrolled synthetic clients.
#![allow(dead_code)]
use super::{
    https::{HttpBackend, Reply, TlsFixture},
    pg::Schema,
};
use std::path::Path;
use tasks_cli::{
    remote::{config, credentials},
    server::{transport::ServiceState, Registration},
    AppError,
};
use uuid::Uuid;

pub struct Host {
    pub server_id: Uuid,
    pub gateway: TlsFixture,
    _backend: HttpBackend,
    pub schema: Schema,
}

impl Host {
    pub fn new(root: &Path, project: Uuid) -> Self {
        Self::with_seed(root, |db| insert_project(db, project, None, "Fixture"))
    }

    pub fn with_seed(root: &Path, seed: impl FnOnce(&mut postgres::Client)) -> Self {
        std::fs::create_dir_all(root).unwrap();
        let mut schema = Schema::new(root);
        seed(&mut schema.0);
        Self::enroll(schema, root).unwrap()
    }

    pub fn enroll(schema: Schema, root: &Path) -> Result<Self, AppError> {
        Self::enroll_clients(schema, &[root])
    }

    /// Multiple roots each get an independent credential and recovery queue.
    /// Their first mutations are released together by the HTTPS gateway.
    pub fn enroll_clients(schema: Schema, roots: &[&Path]) -> Result<Self, AppError> {
        assert!(!roots.is_empty());
        for root in roots {
            if root.join("client.toml").try_exists()? {
                return Err(AppError::validation(
                    "fixture requires an unenrolled test directory",
                ));
            }
        }
        let server = schema.open();
        let server_id = server.server_id();
        let mut clients = Vec::new();
        for root in roots {
            let keys = root.canonicalize()?.join("client");
            let public_key = credentials::generate_key(&keys)?;
            let credential_id = server
                .register(&Registration {
                    public_key,
                    actor_id: "viewer-test".into(),
                    actor_name: "Viewer test".into(),
                    installation_id: Uuid::new_v4(),
                    installation_name: "temporary client".into(),
                })
                .map_err(|error| AppError::Database(error.to_string()))?;
            clients.push((root, keys, credential_id));
        }
        let backend = HttpBackend::new(ServiceState::new(server));
        let reply = if roots.len() == 1 {
            Reply::Proxy(backend.address)
        } else {
            Reply::SimultaneousWrites {
                address: backend.address,
                writers: roots.len(),
            }
        };
        let gateway = TlsFixture::new("127.0.0.1", false, reply);
        for (root, keys, credential_id) in clients {
            config::save(
                root,
                &config::Profile::Remote {
                    server_url: gateway.ipv4_url(),
                    server_id,
                    credential_id,
                    credential_file: keys.join("signing-key.pem"),
                    private_ca: gateway.options().private_ca,
                    connect_timeout_seconds: 5,
                    request_timeout_seconds: 60,
                },
            )?;
        }
        Ok(Self {
            server_id,
            gateway,
            _backend: backend,
            schema,
        })
    }
}

pub fn insert_project(db: &mut postgres::Client, project: Uuid, key: Option<&str>, name: &str) {
    let pid = project.to_string();
    db.execute("INSERT INTO project VALUES ($1,'',1,1,$2)", &[&pid, &key])
        .unwrap();
    db.execute("INSERT INTO projects VALUES ($1,$2)", &[&pid, &name])
        .unwrap();
}
