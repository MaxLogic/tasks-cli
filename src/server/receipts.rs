//! Durable deduplication in the same project transaction as the mutation.
use crate::AppError;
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
        | AppError::InvalidPath(_) => 400,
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
