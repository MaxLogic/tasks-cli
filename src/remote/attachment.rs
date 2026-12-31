//! Signed binary transfers and verified publication to the client filesystem.
use super::{
    client::{api_output, parse_reply, transport_error, RemoteClient},
    protocol::{ApiOutput, DetachAttachments, ReadRequest},
};
use crate::{
    attachment::{envelope, frame, materialize, name, AttachmentError, Limits},
    cli::AttachmentCommand,
    model::{AttachmentRecord, AttachmentSummary},
    output::{CommandPayload, Envelope},
    AppError,
};
use http::Method;
use std::{fs::File, io::Read, path::Path};
use uuid::Uuid;

pub struct VerifiedDownload {
    pub metadata: AttachmentSummary,
    pub bytes: Vec<u8>,
}
pub fn get(
    client: &RemoteClient,
    project: Uuid,
    task: u64,
    attachment: u64,
) -> Result<VerifiedDownload, AppError> {
    let (metadata, bytes) = download_envelope(client, project, task, attachment)?;
    let mut original = Vec::new();
    envelope::decode_to(&bytes, &metadata.name, &mut original, &Limits::PRODUCTION)
        .map_err(|_| AttachmentError::Integrity("download envelope failed verification"))?;
    Ok(VerifiedDownload {
        metadata,
        bytes: original,
    })
}
fn download_envelope(
    client: &RemoteClient,
    project: Uuid,
    task: u64,
    attachment: u64,
) -> Result<(AttachmentSummary, Vec<u8>), AppError> {
    let (metadata, bytes) = download(client, project, &task.to_string(), attachment, false)?;
    Ok((metadata.attachment, bytes))
}
fn download(
    client: &RemoteClient,
    project: Uuid,
    task_ref: &str,
    attachment: u64,
    context: bool,
) -> Result<(frame::DownloadMetadata, Vec<u8>), AppError> {
    let reference = crate::model::parse_task_ref(task_ref).map_err(AppError::validation)?;
    let task = reference.id;
    let canonical_ref = reference.key.as_deref().map_or_else(
        || task.to_string(),
        |key| crate::model::render_keyed_task_id(Some(key), task),
    );
    let query = if context {
        format!("?context=1&task_ref={canonical_ref}")
    } else {
        String::new()
    };
    let reply = client
        .http
        .send_binary(
            Method::GET,
            &format!("/v1/projects/{project}/tasks/{task}/attachments/{attachment}{query}"),
            b"",
            "application/json",
            None,
            0,
            frame::MAX_DOWNLOAD_BYTES,
            client.transfer_timeout(
                frame::MAX_DOWNLOAD_BYTES as u64,
                Limits::PRODUCTION.original_bytes,
            ),
        )
        .map_err(transport_error)?;
    if reply.status != 200 {
        return parse_reply(reply)
            .and_then(api_output)
            .and_then(|_| Err(AppError::validation("unexpected download response")));
    }
    unpack_download(reply.body, project, task, attachment)
}

fn unpack_download(
    mut body: Vec<u8>,
    project: Uuid,
    task: u64,
    attachment: u64,
) -> Result<(frame::DownloadMetadata, Vec<u8>), AppError> {
    let (metadata, envelope) = frame::parse_download(&body, project, task, attachment)?;
    // The verified frame ends with the envelope. Strip the prefix in place
    // so a large download never needs a second envelope-sized allocation.
    let prefix = body.len() - envelope.len();
    body.drain(..prefix);
    Ok((metadata, body))
}

#[allow(clippy::too_many_arguments)]
fn publish_one(
    client: &RemoteClient,
    root: &Path,
    project: &str,
    task_ref: &str,
    id: u64,
    out: Option<&Path>,
    overwrite: bool,
) -> Result<ApiOutput, AppError> {
    let project_id =
        Uuid::parse_str(project).map_err(|_| AppError::validation("invalid project UUID"))?;
    let (metadata, bytes) = download(client, project_id, task_ref, id, true)?;
    let context = metadata
        .context
        .ok_or(AttachmentError::Integrity("missing download task context"))?;
    if context
        .id_key
        .as_deref()
        .is_some_and(|key| crate::model::parse_project_key(key).ok().as_deref() != Some(key))
        || crate::model::parse_task_ref(task_ref)
            .map_err(AppError::validation)?
            .resolve(context.id_key.as_deref())
            .ok()
            != Some(metadata.task_id)
    {
        return Err(AttachmentError::Integrity("download task context mismatch").into());
    }
    let record = AttachmentRecord {
        attachment: metadata.attachment,
        detached_ms: context.detached_ms,
    };
    // The bounded reply stays private until the shared plan checks destinations,
    // verifies decoded bytes, syncs its staged file and publishes without replace.
    let plan = materialize::Plan::new(vec![record], root, project, out, overwrite)?;
    let mut bytes = Some(bytes);
    let items = plan.execute(|_| {
        bytes
            .take()
            .ok_or_else(|| AppError::validation("download already consumed"))
    })?;
    let envelope = Envelope {
        schema_version: 1,
        project_id: Some(project.into()),
        id_key: context.id_key.clone(),
        data: CommandPayload::AttachmentGet {
            id: metadata.task_id,
            display_id: crate::model::render_keyed_task_id(
                context.id_key.as_deref(),
                metadata.task_id,
            ),
            items,
        },
    };
    let text = envelope.text();
    Ok(ApiOutput {
        output: serde_json::to_value(envelope)?,
        text,
        catalog_name: None,
    })
}

#[derive(serde::Deserialize)]
struct MetadataReply {
    project_id: String,
    id_key: Option<String>,
    data: AttachmentPage,
}
#[derive(serde::Deserialize)]
struct AttachmentPage {
    id: u64,
    display_id: String,
    items: Vec<AttachmentRecord>,
    has_more: bool,
    next_after: Option<String>,
}
fn publish(
    client: &RemoteClient,
    root: &Path,
    project: &str,
    task_ref: &str,
    requested: &[String],
    out: Option<&Path>,
    overwrite: bool,
) -> Result<ApiOutput, AppError> {
    if requested.len() > 32 {
        return Err(AppError::usage(
            "at most 32 attachment IDs may be selected by get",
        ));
    }
    let mut ids = requested
        .iter()
        .map(|s| attachment_id(s))
        .collect::<Result<Vec<_>, _>>()?;
    ids.sort_unstable();
    ids.dedup();
    // Preserve the query route's typed refusals for missing/out-of-range IDs.
    // Only valid numeric route IDs can use the direct download optimization.
    if ids.len() == 1
        && crate::model::parse_task_ref(task_ref)
            .is_ok_and(|reference| reference.id > 0 && reference.id <= i64::MAX as u64)
    {
        return publish_one(client, root, project, task_ref, ids[0], out, overwrite);
    }
    let mut after = None;
    let mut records = Vec::new();
    let metadata = loop {
        let reply = query(
            client,
            project,
            ReadRequest::Attachments {
                id: task_ref.into(),
                all: !ids.is_empty(),
                after,
                limit: 100,
            },
        )?;
        let metadata: MetadataReply = serde_json::from_value(reply.output)?;
        for record in &metadata.data.items {
            if ids.is_empty() || ids.binary_search(&record.attachment.id).is_ok() {
                records.push(record.clone());
            }
        }
        if !metadata.data.has_more || (!ids.is_empty() && records.len() == ids.len()) {
            break metadata;
        }
        let next = metadata
            .data
            .next_after
            .as_deref()
            .map(attachment_id)
            .transpose()?
            .filter(|next| after.is_none_or(|last| *next > last))
            .ok_or_else(|| AppError::validation("invalid attachment pagination response"))?;
        after = Some(next);
    };
    let missing = ids
        .iter()
        .filter(|id| !records.iter().any(|r| r.attachment.id == **id))
        .map(|id| format!("A{id}"))
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(AppError::NotFound(format!(
            "attachments {} do not belong to {}",
            missing.join(", "),
            metadata.data.display_id
        )));
    }
    let project_id =
        Uuid::parse_str(project).map_err(|_| AppError::validation("invalid project UUID"))?;
    if metadata.project_id != project {
        return Err(AttachmentError::Integrity("attachment metadata project mismatch").into());
    }
    let expected = records
        .iter()
        .map(|r| (r.attachment.id, r.attachment.clone()))
        .collect::<std::collections::BTreeMap<_, _>>();
    let plan = materialize::Plan::new(records, root, project, out, overwrite)?;
    let items = plan.execute(|id| {
        let (summary, bytes) = download_envelope(client, project_id, metadata.data.id, id)?;
        if expected.get(&id) != Some(&summary) {
            return Err(
                AttachmentError::Integrity("download metadata changed after preflight").into(),
            );
        }
        Ok(bytes)
    })?;
    let envelope = Envelope {
        schema_version: 1,
        project_id: Some(metadata.project_id),
        id_key: metadata.id_key,
        data: CommandPayload::AttachmentGet {
            id: metadata.data.id,
            display_id: metadata.data.display_id,
            items,
        },
    };
    let text = envelope.text();
    Ok(ApiOutput {
        output: serde_json::to_value(envelope)?,
        text,
        catalog_name: None,
    })
}
fn query(
    client: &RemoteClient,
    project: &str,
    request: ReadRequest,
) -> Result<ApiOutput, AppError> {
    api_output(client.read(
        Method::POST,
        &format!("/v1/projects/{project}/query"),
        &serde_json::to_vec(&request)?,
    )?)
}
pub fn attachment_id(text: &str) -> Result<u64, AppError> {
    let text = text.strip_prefix(['A', 'a']).unwrap_or(text);
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(AppError::validation(
            "attachment ID must be A<n> or a positive number",
        ));
    }
    text.parse::<u64>()
        .ok()
        .filter(|id| *id > 0 && *id <= i64::MAX as u64)
        .ok_or_else(|| AppError::validation("attachment ID must be A<n> or a positive number"))
}
fn quota() -> AppError {
    AppError::Coded {
        code: "attachment_batch_too_large",
        exit: 2,
        message: "attachment batch exceeds 32 items or 512 MiB of originals".into(),
    }
}
fn open_source(path: &Path) -> Result<File, AppError> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A FIFO can block on open before handle-based validation runs.
        options.custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32);
    }
    let file = options
        .open(path)
        .map_err(|error| AppError::io_path("open attachment", path, error))?;
    if !file.metadata()?.is_file() {
        return Err(AppError::io_path(
            "read attachment",
            path,
            std::io::Error::other("expected a regular file"),
        ));
    }
    Ok(file)
}

fn image_name_at(time: time::OffsetDateTime) -> String {
    let now = time.to_offset(time::UtcOffset::UTC);
    format!(
        "clipboard-{:04}{:02}{:02}T{:02}{:02}{:02}Z.png",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

/// Check every opened source before reading any of them; encode from those same handles.
pub fn encode_files(
    files: &[std::path::PathBuf],
    display_name: Option<&str>,
) -> Result<Vec<(String, envelope::ValidatedEnvelope)>, AppError> {
    let limits = Limits::PRODUCTION;
    if files.is_empty() || files.len() > limits.batch_count as usize {
        return Err(quota());
    }
    if display_name.is_some() && files.len() != 1 {
        return Err(AppError::usage("--name requires one file"));
    }
    let mut total = 0u64;
    let mut sources = Vec::new();
    for path in files {
        let display = display_name
            .or_else(|| path.file_name().and_then(|v| v.to_str()))
            .ok_or_else(|| AppError::validation("attachment filename must be UTF-8 or use --name"))?
            .to_string();
        name::validate(&display, &limits)?;
        if path == Path::new("-") {
            if display_name.is_none() || files.len() != 1 {
                return Err(AppError::usage("stdin requires one --file - and --name"));
            }
            sources.push((display, None));
            continue;
        }
        let file = open_source(path)?;
        let metadata = file.metadata()?;
        if metadata.len() > limits.original_bytes {
            return Err(AttachmentError::OriginalTooLarge {
                measured: metadata.len(),
                limit: limits.original_bytes,
            }
            .into());
        }
        total = total.checked_add(metadata.len()).ok_or_else(quota)?;
        if total > limits.batch_original_bytes {
            return Err(quota());
        }
        sources.push((display, Some(file)));
    }
    let mut results = Vec::with_capacity(sources.len());
    let mut remaining = limits.batch_original_bytes;
    let mut transport = frame::MAX_UPLOAD_BYTES;
    for (name, file) in sources {
        #[cfg(feature = "test-hooks")]
        if let Some(path) = std::env::var_os("TASKS_TEST_ENCODE_LOG") {
            use std::io::Write;
            writeln!(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)?,
                "encode"
            )?;
        }
        let reader: Box<dyn Read> = match file {
            Some(file) => Box::new(file),
            None => Box::new(std::io::stdin()),
        };
        let encoded = encode_with_budget(reader, &name, &limits, remaining)?;
        remaining -= encoded.original_size();
        transport = transport
            .checked_sub(encoded.bytes().len())
            .ok_or_else(frame::upload_size_error)?;
        results.push((name, encoded));
    }
    crate::attachment::prepare::preflight(results.iter().map(|(_, v)| v.bytes()), &limits)?;
    Ok(results)
}
// Only one byte beyond the remaining budget can be consumed even when
// a source grows after its size check or comes from stdin.
fn encode_with_budget(
    source: impl Read,
    name: &str,
    limits: &Limits,
    remaining: u64,
) -> Result<envelope::ValidatedEnvelope, AppError> {
    let effective = Limits {
        original_bytes: remaining.min(limits.original_bytes),
        ..*limits
    };
    match envelope::encode(
        source.take(effective.original_bytes.saturating_add(1)),
        name,
        &effective,
    ) {
        Err(AttachmentError::OriginalTooLarge { .. }) if remaining < limits.original_bytes => {
            Err(quota())
        }
        other => Ok(other?),
    }
}
pub fn add(
    client: &RemoteClient,
    root: &Path,
    project: &str,
    task_ref: &str,
    expected: u64,
    items: Vec<(String, envelope::ValidatedEnvelope)>,
    request_id: Option<Uuid>,
) -> Result<ApiOutput, AppError> {
    let task = crate::model::parse_task_ref(task_ref)
        .map_err(AppError::validation)?
        .id;
    let metadata = frame::UploadMetadata {
        format: 1,
        task_ref: task_ref.into(),
        expect_version: expected,
        items: items
            .iter()
            .map(|(name, value)| frame::UploadItem {
                name: name.clone(),
                original_size: value.original_size(),
                original_sha256: value.sha256().into(),
                stored_size: value.bytes().len() as u64,
            })
            .collect(),
        attribution: crate::attribution::current(),
    };
    let bytes = frame::upload(
        &metadata,
        &items.iter().map(|(_, v)| v.bytes()).collect::<Vec<_>>(),
    )?;
    client.write_binary(
        root,
        &format!("/v1/projects/{project}/tasks/{task}/attachments"),
        &bytes,
        request_id,
    )
}
fn clipboard_error(error: crate::clipboard::ClipboardCaptureError) -> AppError {
    let exit = match error.exit_code() {
        2 => 2,
        4 => 4,
        _ => 6,
    };
    AppError::Coded {
        code: error.code(),
        exit,
        message: error.to_string(),
    }
}
fn capture(root: &Path) -> Result<crate::clipboard::ClipboardCapture, AppError> {
    let private = root.join("client");
    crate::private_fs::create_dir(&private)?;
    let dir = private.join(format!("capture-{}", Uuid::new_v4()));
    crate::private_fs::create_dir(&dir)?;
    let result = crate::clipboard::read_attachments(&dir).map_err(clipboard_error);
    std::fs::remove_dir(&dir)?;
    result
}
pub fn execute(
    client: &RemoteClient,
    root: &Path,
    project: &str,
    command: &AttachmentCommand,
) -> Result<ApiOutput, AppError> {
    match command {
        AttachmentCommand::Add {
            id,
            expect_version,
            file,
            name,
            clipboard,
            clipboard_token,
            request_id,
        } => {
            let items = if *clipboard {
                let capture = capture(root)?;
                if let Some(token) = clipboard_token {
                    crate::clipboard::verify_capture_token(&capture, token)
                        .map_err(clipboard_error)?;
                }
                if let Some(image) = capture.image {
                    let name = image_name_at(time::OffsetDateTime::now_utc());
                    let encoded = envelope::encode(image.as_slice(), &name, &Limits::PRODUCTION)?;
                    vec![(name, encoded)]
                } else {
                    encode_files(&capture.files, None)?
                }
            } else {
                encode_files(file, name.as_deref())?
            };
            add(
                client,
                root,
                project,
                id,
                *expect_version,
                items,
                *request_id,
            )
        }
        AttachmentCommand::List {
            id,
            all,
            after,
            limit,
        } => query(
            client,
            project,
            ReadRequest::Attachments {
                id: id.clone(),
                all: *all,
                after: after.as_deref().map(attachment_id).transpose()?,
                limit: limit.unwrap_or(100),
            },
        ),
        AttachmentCommand::Detach {
            id,
            attachment,
            expect_version,
            request_id,
        } => {
            let reference = crate::model::parse_task_ref(id).map_err(AppError::validation)?;
            let task = reference.id;
            // Preserve typed read refusals for IDs outside the route range.
            if task == 0 || task > i64::MAX as u64 {
                query(
                    client,
                    project,
                    ReadRequest::Attachments {
                        id: id.clone(),
                        all: false,
                        after: None,
                        limit: 1,
                    },
                )?;
            }
            let target = format!("/v1/projects/{project}/tasks/{task}/attachments/detach");
            let payload = serde_json::to_value(DetachAttachments {
                task_ref: reference
                    .key
                    .map(|key| crate::model::render_keyed_task_id(Some(&key), task)),
                expect_version: *expect_version,
                attachments: attachment
                    .iter()
                    .map(|s| attachment_id(s))
                    .collect::<Result<_, _>>()?,
                attribution: crate::attribution::current(),
            })?;
            match request_id {
                Some(id) => client.write_retained(root, Method::POST, &target, payload, *id),
                None => client.write(root, Method::POST, &target, payload),
            }
        }
        AttachmentCommand::Get {
            id,
            attachment,
            out,
            overwrite,
        } => publish(
            client,
            root,
            project,
            id,
            attachment,
            out.as_deref(),
            *overwrite,
        ),
        AttachmentCommand::Clipboard => {
            let capture = capture(root)?;
            let token = crate::clipboard::capture_token(&capture);
            let mut items = Vec::new();
            if let Some(image) = &capture.image {
                items.push(crate::output::ClipboardAttachmentItem {
                    source: "image".into(),
                    name: "clipboard.png".into(),
                    path: None,
                    original_size: image.len() as u64,
                    kind: "image".into(),
                    media_type: "image/png".into(),
                });
            }
            for path in &capture.files {
                let display = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(|| AppError::validation("clipboard filename must be UTF-8"))?;
                let mut file = open_source(path)?;
                let length = file.metadata()?.len();
                let mut prefix = Vec::new();
                Read::by_ref(&mut file)
                    .take(crate::attachment::sniff::PREFIX_BYTES as u64)
                    .read_to_end(&mut prefix)?;
                let kind = crate::attachment::sniff::sniff(&prefix, display);
                items.push(crate::output::ClipboardAttachmentItem {
                    source: "file".into(),
                    name: display.into(),
                    path: Some(path.display().to_string()),
                    original_size: length,
                    kind: kind.kind.as_str().into(),
                    media_type: kind.media_type.into(),
                });
            }
            let envelope = crate::output::Envelope {
                schema_version: 1,
                project_id: None,
                id_key: None,
                data: crate::output::CommandPayload::AttachmentClipboard {
                    items,
                    skipped: capture.skipped,
                    token,
                },
            };
            let text = envelope.text();
            Ok(ApiOutput {
                output: serde_json::to_value(envelope)?,
                text,
                catalog_name: None,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_reuses_the_reply_buffer_after_validating_the_frame() {
        let project = Uuid::new_v4();
        let name = "image.png";
        let encoded =
            envelope::encode(&b"\x89PNG\r\n\x1a\nexample"[..], name, &Limits::PRODUCTION).unwrap();
        let metadata = frame::DownloadMetadata {
            format: 1,
            project_id: project,
            task_id: 7,
            attachment: AttachmentSummary {
                id: 2,
                display_id: "A2".into(),
                name: name.into(),
                kind: encoded.kind().as_str().into(),
                media_type: encoded.media_type().into(),
                original_size: encoded.original_size(),
                stored_size: encoded.bytes().len() as u64,
                sha256: encoded.sha256().into(),
                added_ms: 1,
            },
            context: None,
        };
        let body = frame::download(&metadata, encoded.bytes()).unwrap();
        assert!(unpack_download(body.clone(), project, 7, 3).is_err());
        assert!(unpack_download(body[..body.len() - 1].to_vec(), project, 7, 2).is_err());
        let allocation = body.as_ptr();
        let (parsed, bytes) = unpack_download(body, project, 7, 2).unwrap();
        assert_eq!(parsed.attachment, metadata.attachment);
        assert_eq!(bytes, encoded.bytes());
        assert_eq!(bytes.as_ptr(), allocation);
    }

    #[test]
    fn clipboard_names_use_utc_calendar_dates() {
        assert_eq!(
            image_name_at(time::OffsetDateTime::UNIX_EPOCH),
            "clipboard-19700101T000000Z.png"
        );
        assert_eq!(
            image_name_at(time::OffsetDateTime::from_unix_timestamp(1_709_251_199).unwrap()),
            "clipboard-20240229T235959Z.png"
        );
    }
    #[test]
    fn running_budget_stops_one_byte_after_the_limit() {
        let mut input = std::io::Cursor::new([42; 128]);
        let error = encode_with_budget(&mut input, "growing.bin", &Limits::PRODUCTION, 8)
            .err()
            .unwrap();
        assert_eq!(error.code(), "attachment_batch_too_large");
        assert_eq!(input.position(), 9);
    }
}
