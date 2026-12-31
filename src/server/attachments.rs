//! Attachment admission, header preflight and decode outside write transactions.
use super::{
    api, receipts::ReceiptResponse, signatures::AuthenticatedRequest, OwnedServer, ServiceError,
};
use crate::{
    attachment::{
        frame,
        prepare::{self, BorrowedPreparedItem},
        Limits,
    },
    AppError,
};
use http::{Method, Uri};
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

pub fn is_download(method: &Method, uri: &Uri) -> bool {
    crate::remote::signing::is_download(method, uri)
}
fn route(uri: &Uri) -> Result<(Uuid, u64), AppError> {
    let parts: Vec<_> = uri.path().split('/').collect();
    if uri.query().is_some() || parts.len() < 7 {
        return Err(AppError::validation("invalid attachment route"));
    }
    let project =
        Uuid::parse_str(parts[3]).map_err(|_| AppError::validation("invalid project UUID"))?;
    let task = parts[5]
        .parse::<u64>()
        .map_err(|_| AppError::validation("invalid task ID"))?;
    if project.is_nil()
        || project.to_string() != parts[3]
        || task == 0
        || task > i64::MAX as u64
        || task.to_string() != parts[5]
    {
        return Err(AppError::validation("noncanonical attachment route"));
    }
    Ok((project, task))
}
fn application_input(error: AppError) -> AppError {
    // Decoder/format failures are untrusted input, never a stored-content failure.
    // Preserve explicit quotas (413), but make malformed envelopes terminal 400.
    match error {
        error @ AppError::Coded { exit: 2, .. } => error,
        AppError::Coded { code, message, .. } => AppError::Coded {
            code,
            message,
            exit: 2,
        },
        error => error,
    }
}
pub(super) fn upload(
    server: &OwnedServer,
    auth: &AuthenticatedRequest,
    uri: &Uri,
    bytes: &[u8],
    operations: Arc<tokio::sync::Semaphore>,
    log: &mut super::request_log::RequestLog,
) -> Result<ReceiptResponse, ServiceError> {
    let (project, task) = match route(uri) {
        Ok(v) => v,
        Err(e) => return api::response(Err(e)),
    };
    let identity = api::identity(auth, &Method::POST, uri)?;
    let pg = &server.pg;
    let body_sha = crate::markdown::sha256(bytes);
    if let Some(reply) = pg.lookup_receipt(project, &identity, &body_sha)? {
        return Ok(reply);
    }
    let prepared = (|| {
        let frame = frame::preflight_upload(bytes, &Limits::PRODUCTION)?;
        log.attachment_sizes(
            frame.metadata.items.len() as u64,
            frame.metadata.items.iter().map(|i| i.stored_size).sum(),
            frame.metadata.items.iter().map(|i| i.original_size).sum(),
        );
        pg.upload_reference(project, task, &frame.metadata.task_ref)?;
        let (metadata, items) = prepare(bytes, frame)?;
        Ok((
            api::context(auth, metadata.attribution.clone())?,
            (metadata, items),
        ))
    })()
    .map_err(application_input);
    let _permit = tokio::runtime::Handle::current()
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(1), operations.acquire_owned()).await
        })
        .map_err(|_| ServiceError::Capacity)?
        .map_err(|_| ServiceError::Capacity)?;
    Ok(pg.mutate(
        project,
        &identity,
        body_sha,
        false,
        prepared,
        |write, (metadata, items)| write.upload(task, metadata, items),
    )?)
}
fn prepare(
    bytes: &[u8],
    frame: frame::UploadFrame,
) -> Result<(frame::UploadMetadata, Vec<BorrowedPreparedItem<'_>>), AppError> {
    let items = frame
        .metadata
        .items
        .iter()
        .zip(frame.ranges)
        .map(|(item, range)| (item.name.clone(), &bytes[range]))
        .collect();
    let prepared = prepare::prepare_borrowed(items, &Limits::PRODUCTION)?;
    Ok((frame.metadata, prepared))
}
pub(crate) struct Download {
    pub metadata: frame::DownloadMetadata,
    pub prefix: Vec<u8>,
    pub envelope: axum::body::Bytes,
}

pub(crate) fn download(server: &OwnedServer, uri: &Uri) -> Result<Download, AppError> {
    // Context is opt-in because existing protocol-2 clients reject unknown
    // frame fields. The signed query carries the complete task reference.
    let task_ref = match uri.query() {
        None => None,
        Some(query) => Some(
            query
                .strip_prefix("context=1&task_ref=")
                .filter(|reference| !reference.contains(['&', '=', '%']))
                .ok_or_else(|| AppError::validation("invalid download context query"))?,
        ),
    };
    let numeric: Uri = uri
        .path()
        .parse()
        .map_err(|_| AppError::validation("invalid attachment route"))?;
    let (project, task) = route(&numeric)?;
    if !server.pg.is_catalogued(project) {
        return Err(AppError::NotFound("unknown server project".into()));
    }
    let id_text = uri
        .path()
        .rsplit('/')
        .next()
        .ok_or_else(|| AppError::validation("invalid attachment ID"))?;
    let id = id_text
        .parse::<u64>()
        .map_err(|_| AppError::validation("invalid attachment ID"))?;
    if id == 0 || id > i64::MAX as u64 || id.to_string() != id_text {
        return Err(AppError::validation("invalid attachment ID"));
    }
    server.pg.download_attachment(project, task, id, task_ref)
}
