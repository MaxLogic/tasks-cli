//! Durable deduplication in the same project transaction as the mutation.
use crate::{store::Store, AppError};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct ReceiptIdentity {
    pub request_id: Uuid,
    pub actor_id: String,
    pub installation_id: Uuid,
    pub route: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReceiptResponse {
    pub status: u16,
    pub body: Value,
    #[serde(skip)]
    pub receipt: Option<crate::remote::protocol::RequestReceipt>,
}

pub fn refusal(error: &AppError) -> Option<ReceiptResponse> {
    let status = match error {
        AppError::Coded {
            exit: 2,
            code:
                "attachment_too_large" | "attachment_original_too_large" | "attachment_batch_too_large",
            ..
        } => 413,
        AppError::Coded { exit: 2, .. } => 400,
        AppError::Coded { exit: 3, .. } => 404,
        AppError::Coded { exit: 4, .. } => 409,
        AppError::VersionConflict { .. } | AppError::StaleSnapshot(_) | AppError::Conflict(_) => {
            409
        }
        AppError::NotFound(_) | AppError::NotFoundCode(_) => 404,
        AppError::ResponseLimit(_) => 413,
        AppError::Usage(_)
        | AppError::Validation(_)
        | AppError::OpenPrerequisites { .. }
        | AppError::InvalidPath(_)
        | AppError::ShaMismatch { .. } => 400,
        _ => return None,
    };
    // Only application errors with public messages enter the durable response.
    let mut body = serde_json::from_str::<Value>(&error.json()).ok()?;
    body["error"]["exit_code"] = json!(error.exit_code());
    Some(ReceiptResponse {
        status,
        body,
        receipt: None,
    })
}

/// Read-only fast path before parsing or decoding an upload. Execute rechecks it
/// under BEGIN IMMEDIATE to close the race with another identical request.
pub fn lookup(
    store: &Store,
    identity: &ReceiptIdentity,
    payload_sha256: &str,
) -> Result<Option<ReceiptResponse>, AppError> {
    let prior = store.conn.query_row("SELECT actor_id,installation_id,route,payload_sha256,status,response_json FROM mutation_receipts WHERE request_id=?1", [identity.request_id.to_string()], |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,u16>(4)?,r.get::<_,String>(5)?))).optional()?;
    let Some((actor, installation, route, digest, status, body)) = prior else {
        return Ok(None);
    };
    if actor != identity.actor_id
        || installation != identity.installation_id.to_string()
        || route != identity.route
        || digest != payload_sha256
    {
        return Ok(Some(ReceiptResponse {
            receipt: None,
            status: 409,
            body: json!({"schema_version":1,"error":{"code":"idempotency_conflict","message":"this request ID belongs to a different request","exit_code":4}}),
        }));
    }
    Ok(Some(ReceiptResponse {
        status,
        body: serde_json::from_str(&body)?,
        receipt: Some(crate::remote::protocol::RequestReceipt {
            request_id: identity.request_id,
            route: identity.route.clone(),
            payload_sha256: digest,
            status,
        }),
    }))
}

/// Owning the connection ensures even a panic drops and rolls back the outer
/// transaction. Callers must prepare/validate typed input before entering here.
pub fn execute(
    store: Store,
    identity: &ReceiptIdentity,
    canonical_request: &[u8],
    mutation: impl FnOnce(&mut Store) -> Result<Value, AppError>,
) -> Result<ReceiptResponse, AppError> {
    execute_hosted(None, store, identity, canonical_request, mutation)
}
pub(super) fn execute_hosted(
    pg: Option<&super::postgres::Authority>,
    store: Store,
    identity: &ReceiptIdentity,
    canonical_request: &[u8],
    mutation: impl FnOnce(&mut Store) -> Result<Value, AppError>,
) -> Result<ReceiptResponse, AppError> {
    execute_hosted_with_envelopes(pg, store, identity, canonical_request, None, mutation)
}

pub(super) fn execute_hosted_with_envelopes(
    pg: Option<&super::postgres::Authority>,
    mut store: Store,
    identity: &ReceiptIdentity,
    canonical_request: &[u8],
    envelopes: Option<&std::collections::HashMap<String, &[u8]>>,
    mutation: impl FnOnce(&mut Store) -> Result<Value, AppError>,
) -> Result<ReceiptResponse, AppError> {
    let digest = crate::markdown::sha256(canonical_request);
    if let Some(pg) = pg {
        if let Some(prior) = pg.lookup_receipt(store.project_id, identity, &digest)? {
            return Ok(prior);
        }
    }
    store.conn.execute_batch("BEGIN IMMEDIATE")?;
    if pg.is_none() {
        let prior = store
            .conn
            .query_row(
                "SELECT actor_id,installation_id,route,payload_sha256,status,response_json
         FROM mutation_receipts WHERE request_id=?1",
                [identity.request_id.to_string()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, u16>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()?;
        if let Some((actor, installation, route, prior_digest, status, body)) = prior {
            if actor != identity.actor_id
                || installation != identity.installation_id.to_string()
                || route != identity.route
                || prior_digest != digest
            {
                return Ok(ReceiptResponse {
                    receipt: None,
                    status: 409,
                    body: json!({"schema_version":1,"error":{
                        "code":"idempotency_conflict", "message":"this request ID belongs to a different request", "exit_code":4
                    }}),
                });
            }
            return Ok(ReceiptResponse {
                receipt: Some(crate::remote::protocol::RequestReceipt {
                    request_id: identity.request_id,
                    route: identity.route.clone(),
                    payload_sha256: digest,
                    status,
                }),
                status,
                body: serde_json::from_str(&body)?,
            });
        }
    }
    if pg.is_some() {
        super::postgres::track(&store.conn)?;
    }
    store.project_key = crate::keys::read_key(&store.conn)?;
    // The complete operation also has a savepoint: an operation consisting of
    // multiple successful store calls must not leak changes on terminal refusal.
    store.conn.execute_batch("SAVEPOINT receipt_operation")?;
    let response = match mutation(&mut store) {
        Ok(body) => {
            store.conn.execute_batch("RELEASE receipt_operation")?;
            ReceiptResponse {
                status: 200,
                body,
                receipt: None,
            }
        }
        Err(error) => {
            store
                .conn
                .execute_batch("ROLLBACK TO receipt_operation; RELEASE receipt_operation")?;
            match refusal(&error) {
                Some(response) => response,
                None => return Err(error),
            }
        }
    };
    let body = serde_json::to_string(&response.body)?;
    if let Some(pg) = pg {
        super::postgres::commit(
            pg,
            &store,
            response.body.get("catalog_name").and_then(Value::as_str),
            Some(super::postgres::PendingReceipt {
                identity,
                payload_sha256: &digest,
                status: response.status,
                response_json: &body,
            }),
            envelopes,
        )?;
    } else {
        store.conn.execute(
            "INSERT INTO mutation_receipts(request_id,actor_id,installation_id,route,payload_sha256,status,response_json)
             VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![identity.request_id.to_string(),identity.actor_id,identity.installation_id.to_string(),identity.route,digest,response.status,body],
        )?;
        store.conn.execute_batch("COMMIT")?;
    }
    Ok(ReceiptResponse {
        receipt: Some(crate::remote::protocol::RequestReceipt {
            request_id: identity.request_id,
            route: identity.route.clone(),
            payload_sha256: digest,
            status: response.status,
        }),
        ..response
    })
}
