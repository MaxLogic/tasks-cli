//! Server-local identity and credential state. No network admin operations.
pub mod api;
pub mod attachments;
mod directory;
mod export;
pub mod postgres;
pub mod receipts;
mod request_log;
pub mod signatures;
pub(crate) mod timing;
pub mod transport;
use crate::AppError;
use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum ServiceError {
    #[error("{message}")]
    UpgradeRequired {
        code: &'static str,
        message: String,
        receipt: Option<crate::remote::protocol::RequestReceipt>,
    },
    #[error("authentication failed: {0}")]
    Unauthorized(&'static str),
    #[error("request clock is outside the allowed window; synchronize client and server UTC")]
    Clock,
    #[error("service capacity is exhausted; retry later with a fresh signed request")]
    Capacity,
    #[error("invalid server input: {0}")]
    Validation(&'static str),
    #[error(transparent)]
    Storage(#[from] AppError),
}
impl From<std::io::Error> for ServiceError {
    fn from(error: std::io::Error) -> Self {
        Self::Storage(error.into())
    }
}
impl From<crate::remote::signing::SigningError> for ServiceError {
    fn from(error: crate::remote::signing::SigningError) -> Self {
        use crate::remote::signing::SigningError;
        match error {
            SigningError::Unauthorized(message) => Self::Unauthorized(message),
            SigningError::Validation(message) => Self::Validation(message),
            SigningError::Clock => Self::Clock,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    pub public_key: [u8; 32],
    pub actor_id: String,
    pub actor_name: String,
    pub installation_id: Uuid,
    pub installation_name: String,
}

/// The PostgreSQL session holds the exclusive service/administrator lease.
pub struct OwnedServer {
    id: Uuid,
    pub(crate) pg: postgres::Authority,
}

impl OwnedServer {
    pub fn server_id(&self) -> Uuid {
        self.id
    }

    pub fn register(&self, registration: &Registration) -> Result<Uuid, ServiceError> {
        for text in [
            &registration.actor_id,
            &registration.actor_name,
            &registration.installation_name,
        ] {
            if text.trim().is_empty() || text.len() > 1024 || text.contains('\0') {
                return Err(ServiceError::Validation(
                    "registration names must be nonempty, at most 1024 bytes and contain no NUL",
                ));
            }
        }
        if registration.installation_id.is_nil() {
            return Err(ServiceError::Validation(
                "installation UUID must not be nil",
            ));
        }
        let key = VerifyingKey::from_bytes(&registration.public_key)
            .map_err(|_| ServiceError::Validation("invalid Ed25519 public key"))?;
        if key.is_weak() {
            return Err(ServiceError::Validation("weak Ed25519 public key"));
        }
        self.pg.register(registration)
    }

    pub fn revoke(&self, id: Uuid) -> Result<(), ServiceError> {
        self.pg.revoke(id)
    }

    pub fn credential(&self, id: Uuid) -> Result<Registration, ServiceError> {
        self.pg.credential(id)
    }

    /// The atomic nonce insert rechecks revocation after signature verification.
    pub fn consume_nonce(
        &self,
        credential: Uuid,
        nonce: &str,
        expires: i64,
        now: i64,
    ) -> Result<(), ServiceError> {
        let _nonce = timing::Phase::Nonce.start();
        self.pg.consume(credential, nonce, expires, now)
    }
}
