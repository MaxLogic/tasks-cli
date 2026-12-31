//! Admission and metadata for immutable, framed attachments.
#[cfg(feature = "server")]
use super::name;
use super::{envelope, Limits};
#[cfg(feature = "server")]
use crate::model::AttachmentSummary;
use crate::AppError;
#[cfg(feature = "server")]
use serde_json::{json, Value};

#[cfg(feature = "server")]
/// A validated view into an immutable, digest-verified transport body. The bytes
/// remain borrowed through COMMIT; only small, recomputed metadata is owned.
pub(crate) struct BorrowedPreparedItem<'a> {
    pub(crate) name: String,
    bytes: &'a [u8],
    pub(crate) metadata: envelope::Metadata,
}

#[cfg(feature = "server")]
impl<'a> BorrowedPreparedItem<'a> {
    pub(crate) fn content_sha256(&self) -> &str {
        &self.metadata.sha256
    }

    pub(crate) fn bytes(&self) -> &'a [u8] {
        self.bytes
    }
}

#[cfg(feature = "server")]
pub(crate) fn prepare_borrowed<'a>(
    items: Vec<(String, &'a [u8])>,
    limits: &Limits,
) -> Result<Vec<BorrowedPreparedItem<'a>>, AppError> {
    // Complete batch admission must precede the first decoder invocation.
    preflight(items.iter().map(|(_, bytes)| *bytes), limits)?;
    for (display_name, _) in &items {
        name::validate(display_name, limits)?;
    }
    items
        .into_iter()
        .map(|(name, bytes)| {
            #[cfg(feature = "test-hooks")]
            if let Some(log) = std::env::var_os("TASKS_TEST_DECODE_LOG") {
                use std::io::Write;
                writeln!(
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(log)?,
                    "decode"
                )?;
            }
            let metadata = envelope::decode_to(bytes, &name, std::io::sink(), limits)?;
            Ok(BorrowedPreparedItem {
                name,
                bytes,
                metadata,
            })
        })
        .collect()
}

pub(crate) fn quota_error(code: &'static str, message: String) -> AppError {
    AppError::Coded {
        code,
        exit: 2,
        message,
    }
}

/// Header-only batch admission, also usable before validation by transport callers.
/// Check count first and all declared sizes before any caller starts decoding.
pub fn preflight<'a>(
    bytes: impl IntoIterator<Item = &'a [u8]>,
    limits: &Limits,
) -> Result<(), AppError> {
    let bytes: Vec<_> = bytes.into_iter().collect();
    if bytes.len() > limits.batch_count as usize {
        return Err(quota_error(
            "attachment_batch_too_large",
            format!(
                "{} files; per-command limit is {} files",
                bytes.len(),
                limits.batch_count
            ),
        ));
    }
    let mut total = 0u64;
    for bytes in bytes {
        let header = envelope::parse_header(bytes)?;
        if header.payload_len > limits.payload_bytes {
            return Err(super::AttachmentError::TooLarge {
                measured: header.payload_len,
                limit: limits.payload_bytes,
            }
            .into());
        }
        if header.original_size > limits.original_bytes {
            return Err(super::AttachmentError::OriginalTooLarge {
                measured: header.original_size,
                limit: limits.original_bytes,
            }
            .into());
        }
        total = total.checked_add(header.original_size).ok_or_else(|| {
            quota_error(
                "attachment_batch_too_large",
                format!(
                    "original-byte sum exceeds u64; per-command limit is {} original bytes",
                    limits.batch_original_bytes
                ),
            )
        })?;
        if total > limits.batch_original_bytes {
            return Err(quota_error(
                "attachment_batch_too_large",
                format!(
                    "{total} original bytes; per-command limit is {} original bytes",
                    limits.batch_original_bytes
                ),
            ));
        }
    }
    Ok(())
}

#[cfg(feature = "server")]
pub fn project_quota(limits: &Limits) -> Result<u64, AppError> {
    #[cfg(feature = "test-hooks")]
    if let Ok(raw) = std::env::var("TASKS_TEST_PROJECT_ATTACHMENT_QUOTA") {
        let quota: u64 = raw.parse().map_err(|_| {
            AppError::Usage("TASKS_TEST_PROJECT_ATTACHMENT_QUOTA must be a byte count".into())
        })?;
        return Ok(quota.min(limits.project_stored_bytes));
    }
    Ok(limits.project_stored_bytes)
}

#[cfg(feature = "server")]
pub fn references(attachments: &[AttachmentSummary]) -> Value {
    Value::Array(attachments.iter().map(|a| json!({"id":a.id,"name":a.name,"kind":a.kind,"media_type":a.media_type,"original_size":a.original_size,"sha256":a.sha256})).collect())
}
