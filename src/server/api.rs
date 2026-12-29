//! Typed operations for authenticated PostgreSQL-backed projects.
use super::{
    receipts::{self, ReceiptIdentity, ReceiptResponse},
    signatures::AuthenticatedRequest,
    OwnedServer, ServiceError,
};
use crate::{
    model::Attribution,
    output::{CommandPayload, Envelope},
    AppError,
};
use axum::http::{Method, Uri};
use serde::Serialize;
use serde_json::{json, Value};
use uuid::Uuid;

pub use crate::remote::protocol::*;

pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
pub(crate) fn bounded_json(value: &impl Serialize) -> Result<Vec<u8>, AppError> {
    struct Bounded {
        bytes: Vec<u8>,
        exceeded: bool,
    }
    impl std::io::Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > MAX_RESPONSE_BYTES.saturating_sub(self.bytes.len()) {
                self.exceeded = true;
                return Err(std::io::Error::other("response byte budget"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut out = Bounded {
        bytes: vec![],
        exceeded: false,
    };
    if let Err(error) = serde_json::to_writer(&mut out, value) {
        if out.exceeded {
            return Err(AppError::ResponseLimit("response exceeds 16 MiB. Split the read into smaller requests or use streamed export".into()));
        }
        return Err(error.into());
    }
    Ok(out.bytes)
}
#[derive(Serialize)]
struct ApiOutputRef<'a, T: Serialize> {
    output: &'a T,
    text: &'a str,
}

pub(crate) type AttachmentLogInfo = (&'static str, u64, u64, u64);

pub(crate) enum EncodedReply {
    JsonBytes {
        status: u16,
        bytes: Vec<u8>,
        attachment_log: Option<AttachmentLogInfo>,
    },
    Structured(ReceiptResponse),
}

fn attachment_log_for_payload(data: &CommandPayload) -> Option<AttachmentLogInfo> {
    match data {
        CommandPayload::AttachmentList { items, .. } => {
            let mut stored = 0u64;
            let mut original = 0u64;
            for item in items {
                stored = stored.checked_add(item.attachment.stored_size)?;
                original = original.checked_add(item.attachment.original_size)?;
            }
            Some(("attachment_list", items.len() as u64, stored, original))
        }
        _ => None,
    }
}

pub(super) fn encode_payload_bytes(
    project_id: Option<String>,
    id_key: Option<String>,
    data: CommandPayload,
) -> Result<(Vec<u8>, Option<AttachmentLogInfo>), AppError> {
    let _encode = super::timing::Phase::Encode.start();
    let attachment_log = attachment_log_for_payload(&data);
    let envelope = Envelope {
        schema_version: 1,
        project_id,
        id_key,
        data,
    };
    let text = envelope.text();
    if text.len() > MAX_RESPONSE_BYTES {
        return Err(AppError::ResponseLimit(
            "text response exceeds 16 MiB. Split the read".into(),
        ));
    }
    let bytes = bounded_json(&ApiOutputRef {
        output: &envelope,
        text: &text,
    })?;
    Ok((bytes, attachment_log))
}

fn output(data: CommandPayload) -> Result<Value, AppError> {
    let (bytes, _) = encode_payload_bytes(None, None, data)?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn encoded_result(
    result: Result<(Vec<u8>, Option<AttachmentLogInfo>), AppError>,
) -> Result<EncodedReply, ServiceError> {
    match result {
        Ok((bytes, attachment_log)) => Ok(EncodedReply::JsonBytes {
            status: 200,
            bytes,
            attachment_log,
        }),
        Err(error) => match receipts::refusal(&error) {
            Some(reply) => Ok(EncodedReply::Structured(reply)),
            None => Err(error.into()),
        },
    }
}

fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, AppError> {
    serde_json::from_slice(bytes)
        .map_err(|_| AppError::validation("invalid API JSON or unsupported fields"))
}
pub(crate) fn response(result: Result<Value, AppError>) -> Result<ReceiptResponse, ServiceError> {
    match result {
        Ok(body) => Ok(ReceiptResponse {
            status: 200,
            body,
            receipt: None,
        }),
        Err(error) => match receipts::refusal(&error) {
            Some(response) => Ok(response),
            None => Err(error.into()),
        },
    }
}
fn not_found() -> AppError {
    AppError::NotFound("unknown server project".into())
}
fn catalogued(server: &OwnedServer, id: Uuid) -> bool {
    let _catalog = super::timing::Phase::Catalog.start();
    server.pg.is_catalogued(id)
}

pub(crate) fn identity(
    auth: &AuthenticatedRequest,
    method: &Method,
    uri: &Uri,
) -> Result<ReceiptIdentity, ServiceError> {
    Ok(ReceiptIdentity {
        request_id: auth
            .idempotency_key
            .ok_or(ServiceError::Validation("mutation requires a request UUID"))?,
        actor_id: auth.registration.actor_id.clone(),
        installation_id: auth.registration.installation_id,
        route: format!("{method} {uri}"),
    })
}
fn canonical(bytes: &[u8]) -> Result<Vec<u8>, AppError> {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(value) => Ok(serde_json::to_vec(&value)?),
        Err(_) => Ok(bytes.to_vec()),
    }
}
pub(crate) fn context(
    auth: &AuthenticatedRequest,
    mut attribution: Attribution,
) -> Result<String, AppError> {
    auth.apply_identity(&mut attribution);
    attribution.validated_json()
}

enum QueryOutput {
    Payload {
        project_id: String,
        project_key: Option<String>,
        data: Box<CommandPayload>,
    },
    Titles(TitlesResult),
}

fn execute_query(
    server: &OwnedServer,
    project: Uuid,
    request: ReadRequest,
) -> Result<QueryOutput, AppError> {
    // A UUID that owns only refusal receipts is never a readable project.
    if !catalogued(server, project) {
        return Err(not_found());
    }
    let _query = super::timing::Phase::Query.start();
    let pg = &server.pg;
    let (project_key, data) = match request {
        ReadRequest::History {
            id,
            after,
            limit,
            event,
        } => pg.history(project, &id, after, limit, event)?,
        ReadRequest::ProjectHistory { after, limit } => {
            pg.project_history(project, after, limit)?
        }
        ReadRequest::ProjectKey => {
            let project_key = pg.project_key_direct(project)?;
            (
                project_key.clone(),
                CommandPayload::ProjectKey {
                    project_key,
                    previous_key: None,
                },
            )
        }
        ReadRequest::Rules => {
            let (key, rules) = pg.rules_direct(project)?;
            (key, CommandPayload::RulesShow(rules))
        }
        ReadRequest::Titles { references } => {
            return Ok(QueryOutput::Titles(pg.titles(project, references)?))
        }
        other => pg.task_read(project, other)?,
    };
    Ok(QueryOutput::Payload {
        project_id: project.to_string(),
        project_key,
        data: Box::new(data),
    })
}

fn encode_query_output_bytes(
    out: QueryOutput,
) -> Result<(Vec<u8>, Option<AttachmentLogInfo>), AppError> {
    match out {
        QueryOutput::Payload {
            project_id,
            project_key,
            data,
        } => encode_payload_bytes(Some(project_id), project_key, *data),
        QueryOutput::Titles(titles) => {
            let _encode = super::timing::Phase::Encode.start();
            Ok((bounded_json(&titles)?, None))
        }
    }
}

pub(super) enum Mutation {
    Detach(u64, DetachAttachments),
    Create(CreateTask),
    Update(u64, UpdateTask),
    Rules(SetRules),
    Key(SetKey),
    ViewerUpdate(crate::viewer::UpdateRequest, Attribution),
    Archive(SetArchive),
}
impl Mutation {
    fn attribution(&self) -> &Attribution {
        match self {
            Self::Detach(_, v) => &v.attribution,
            Self::Create(v) => &v.attribution,
            Self::Update(_, v) => &v.attribution,
            Self::Rules(v) => &v.attribution,
            Self::Key(v) => &v.attribution,
            Self::ViewerUpdate(_, a) => a,
            Self::Archive(v) => &v.attribution,
        }
    }
}

fn create_project(
    server: &OwnedServer,
    auth: &AuthenticatedRequest,
    method: &Method,
    uri: &Uri,
    bytes: &[u8],
) -> Result<ReceiptResponse, ServiceError> {
    // Without a usable UUID there is no affected project receipt store.
    let value: Value = match parse(bytes) {
        Ok(v) => v,
        Err(error) => return response(Err(error)),
    };
    let project = value
        .get("project_id")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
        .filter(|id| !id.is_nil());
    let Some(project) = project else {
        return response(Err(AppError::validation(
            "project creation requires a non-nil UUID",
        )));
    };
    let prepared = parse::<CreateProject>(bytes).and_then(|request| {
        if request.name.trim().is_empty() || request.name.len() > 1024 {
            return Err(AppError::validation(
                "project name must contain 1-1024 bytes",
            ));
        }
        Ok((context(auth, request.attribution.clone())?, request))
    });
    let id = identity(auth, method, uri)?;
    Ok(server.pg.mutate(
        project,
        &id,
        crate::markdown::sha256(&canonical(bytes)?),
        true,
        prepared,
        |write, v| write.create_project(v, server.server_id()),
    )?)
}

fn projects(server: &OwnedServer, uri: &Uri) -> Result<ReceiptResponse, ServiceError> {
    let mut after = String::new();
    let mut limit = 20usize;
    if let Some(query) = uri.query() {
        let mut seen = std::collections::HashSet::new();
        for part in query.split('&') {
            let (key, value) = part
                .split_once('=')
                .ok_or(ServiceError::Validation("invalid catalog cursor"))?;
            if !seen.insert(key) {
                return Err(ServiceError::Validation("duplicate catalog parameter"));
            }
            match key {
                "after" => {
                    after = Uuid::parse_str(value)
                        .map_err(|_| ServiceError::Validation("invalid catalog cursor"))?
                        .to_string()
                }
                "limit" => {
                    limit = value
                        .parse()
                        .map_err(|_| ServiceError::Validation("invalid catalog limit"))?
                }
                _ => return Err(ServiceError::Validation("unknown catalog parameter")),
            }
        }
    }
    if !(1..=100).contains(&limit) {
        return Err(ServiceError::Validation("catalog limit must be 1-100"));
    }
    Ok(ReceiptResponse {
        receipt: None,
        status: 200,
        body: server.pg.projects_page(&after, limit)?,
    })
}

fn viewer_projects_payload(server: &OwnedServer, bytes: &[u8]) -> Result<CommandPayload, AppError> {
    let input: ViewerProjectsRequest = parse(bytes)?;
    if input.root_matches.len() > 10_000 {
        return Err(AppError::validation("too many root matches"));
    }
    let snapshots = server.pg.viewer_projects_snapshots()?;
    crate::viewer::projects_from_pg_snapshots(input.request, snapshots, &input.root_matches)
        .map(CommandPayload::ViewerProjects)
}

fn viewer_projects(server: &OwnedServer, bytes: &[u8]) -> Result<ReceiptResponse, ServiceError> {
    response(viewer_projects_payload(server, bytes).and_then(output))
}

fn viewer_projects_encoded(
    server: &OwnedServer,
    bytes: &[u8],
) -> Result<EncodedReply, ServiceError> {
    encoded_result(
        viewer_projects_payload(server, bytes).and_then(|p| encode_payload_bytes(None, None, p)),
    )
}

/// Capability and viewer operation advertisements share the C1 remote source
/// and the process-isolated compatibility hook.
fn remote_attachment_operations() -> &'static [&'static str] {
    #[cfg(feature = "test-hooks")]
    if std::env::var_os("TASKS_TEST_NO_ATTACHMENTS_CAPABILITY").is_some() {
        return &[];
    }
    crate::attachment::frame::VIEWER_OPERATIONS
}

/// HTTP transport entry point: encodes read payloads in a single pass directly
/// to JSON bytes, avoiding intermediate `serde_json::Value` trees.
pub(crate) fn handle_encoded(
    server: &OwnedServer,
    auth: &AuthenticatedRequest,
    method: &Method,
    uri: &Uri,
    bytes: &[u8],
) -> Result<EncodedReply, ServiceError> {
    if *method == Method::POST && uri.path() == "/v1/viewer/projects" && uri.query().is_none() {
        return viewer_projects_encoded(server, bytes);
    }
    if *method == Method::POST && uri.query().is_none() {
        let parts = uri.path().split('/').collect::<Vec<_>>();
        if parts.len() == 5 && parts[1] == "v1" && parts[2] == "projects" && parts[4] == "query" {
            let project = match Uuid::parse_str(parts[3]) {
                Ok(id) if !id.is_nil() && id.to_string() == parts[3] => id,
                _ => {
                    return Ok(EncodedReply::Structured(response(Err(
                        AppError::validation("project route requires a canonical non-nil UUID"),
                    ))?));
                }
            };
            let input: ReadRequest = match parse(bytes) {
                Ok(v) => v,
                Err(error) => return Ok(EncodedReply::Structured(response(Err(error))?)),
            };
            let encoded = execute_query(server, project, input).and_then(encode_query_output_bytes);
            return encoded_result(encoded);
        }
    }
    Ok(EncodedReply::Structured(handle(
        server, auth, method, uri, bytes,
    )?))
}

/// Called only after signature verification, nonce admission and body digest.
pub fn handle(
    server: &OwnedServer,
    auth: &AuthenticatedRequest,
    method: &Method,
    uri: &Uri,
    bytes: &[u8],
) -> Result<ReceiptResponse, ServiceError> {
    if matches!(uri.path(), "/v1/directory" | "/v1/report" | "/v1/links")
        || uri.path().starts_with("/v1/links/")
    {
        return super::directory::handle(&server.pg, auth, method, uri, bytes);
    }
    if *method == Method::GET && uri.path() == "/v1/info" {
        if uri.query().is_some() {
            return Err(ServiceError::Validation(
                "info does not accept query parameters",
            ));
        }
        let mut capabilities = vec![
            "typed-task-api",
            "project-catalog",
            "atomic-receipts",
            "request-bound-receipts",
            "ed25519-signatures",
            "persistent-replay-protection",
            "task-links-v1",
            "cross-project-report-v1",
        ];
        if !remote_attachment_operations().is_empty() {
            capabilities.push("attachments-v1");
        }
        return Ok(ReceiptResponse {
            receipt: None,
            status: 200,
            body: json!({
                "protocol_version":crate::remote::signing::PROTOCOL_VERSION,
                "min_protocol_version":crate::remote::signing::MIN_PROTOCOL_VERSION,
                "max_protocol_version":crate::remote::signing::MAX_PROTOCOL_VERSION,
                "server_id":server.server_id(),"ready":true,"capabilities":capabilities
            }),
        });
    }
    if *method == Method::GET && uri.path() == "/v1/viewer/info" {
        if uri.query().is_some() {
            return response(Err(AppError::validation(
                "viewer info does not accept query parameters",
            )));
        }
        let mut info = crate::viewer::info();
        info.operations
            .extend_from_slice(remote_attachment_operations());
        let result = output(CommandPayload::ViewerInfo(info)).map(|mut value| {
            value["output"]["data"]["backend"] = json!("remote");
            value["output"]["data"]["receipt_recovery"] = json!(true);
            value
        });
        return response(result);
    }
    if *method == Method::POST && uri.path() == "/v1/viewer/projects" && uri.query().is_none() {
        return viewer_projects(server, bytes);
    }
    if uri.path() == "/v1/projects" {
        if *method == Method::GET {
            return match projects(server, uri) {
                Err(ServiceError::Validation(message)) => {
                    response(Err(AppError::validation(message)))
                }
                other => other,
            };
        }
        if *method == Method::POST && uri.query().is_none() {
            return create_project(server, auth, method, uri, bytes);
        }
    }
    let parts = uri.path().split('/').collect::<Vec<_>>();
    if parts.len() < 5 || parts[1] != "v1" || parts[2] != "projects" {
        return response(Err(AppError::NotFound("unknown API route".into())));
    }
    let project = match Uuid::parse_str(parts[3]) {
        Ok(id) if !id.is_nil() && id.to_string() == parts[3] => id,
        _ => {
            return response(Err(AppError::validation(
                "project route requires a canonical non-nil UUID",
            )))
        }
    };
    if uri.query().is_some() {
        return response(Err(AppError::validation(
            "project route does not accept query parameters",
        )));
    }
    if parts.len() == 5 && parts[4] == "query" && *method == Method::POST {
        let input = match parse(bytes) {
            Ok(v) => v,
            Err(error) => return response(Err(error)),
        };
        let result = execute_query(server, project, input)
            .and_then(encode_query_output_bytes)
            .and_then(|(bytes, _)| Ok(serde_json::from_slice(&bytes)?));
        return response(result);
    }
    if parts.len() == 5 && parts[4] == "export" && *method == Method::GET {
        return Err(ServiceError::Validation(
            "exports require the streaming HTTP transport",
        ));
    }
    let prepared: Result<Mutation, AppError> = match (method.as_str(), parts.len(), parts[4]) {
        ("POST", 8, "tasks") if parts[6] == "attachments" && parts[7] == "detach" => {
            match parts[5].parse::<u64>() {
                Ok(id) if id > 0 && id <= i64::MAX as u64 && id.to_string() == parts[5] => {
                    parse(bytes).map(|v| Mutation::Detach(id, v))
                }
                _ => Err(AppError::validation("invalid task route")),
            }
        }
        ("POST", 5, "tasks") => parse(bytes).map(Mutation::Create),
        ("PATCH", 6, "tasks") => match parts[5].parse::<u64>() {
            Ok(id) if id > 0 && id <= i64::MAX as u64 && id.to_string() == parts[5] => {
                parse(bytes).map(|v| Mutation::Update(id, v))
            }
            _ => {
                return response(Err(AppError::validation(
                    "task route requires a positive numeric ID",
                )))
            }
        },
        ("PUT", 5, "rules") => parse(bytes).map(Mutation::Rules),
        ("PUT", 5, "key") => parse(bytes).map(Mutation::Key),
        ("PATCH", 6, "viewer") if parts[5] == "update" => {
            parse::<ViewerUpdate>(bytes).and_then(|v| {
                Ok(Mutation::ViewerUpdate(
                    crate::viewer::update_request(v.request)?,
                    v.attribution,
                ))
            })
        }
        ("PUT", 5, "archive") => parse(bytes).map(Mutation::Archive),
        _ => return response(Err(AppError::NotFound("unknown API route".into()))),
    };
    let prepared = prepared.and_then(|v| Ok((context(auth, v.attribution().clone())?, v)));
    let id = identity(auth, method, uri)?;
    Ok(server.pg.mutate(
        project,
        &id,
        crate::markdown::sha256(&canonical(bytes)?),
        false,
        prepared,
        |write, v| write.apply(v),
    )?)
}

pub(crate) enum ExportPreparation {
    Ready(Uuid, Box<postgres::Client>),
    Refused(ReceiptResponse),
}
pub(crate) fn prepare_export(
    server: &OwnedServer,
    uri: &Uri,
) -> Result<ExportPreparation, ServiceError> {
    let parts = uri.path().split('/').collect::<Vec<_>>();
    let refusal = |status, code, message| {
        ExportPreparation::Refused(ReceiptResponse {
            receipt: None,
            status,
            body: json!({"schema_version":1,"error":{"code":code,"message":message,"exit_code":if status==404{3}else{2}}}),
        })
    };
    if parts.len() != 5 || parts[1] != "v1" || parts[2] != "projects" || parts[4] != "export" {
        return Ok(refusal(404, "not_found", "unknown API route"));
    }
    let project = match Uuid::parse_str(parts[3]) {
        Ok(id) if !id.is_nil() && id.to_string() == parts[3] => id,
        _ => {
            return Ok(refusal(
                400,
                "validation",
                "project route requires a canonical non-nil UUID",
            ))
        }
    };
    if uri.query().is_some() {
        return Ok(refusal(
            400,
            "validation",
            "export does not accept query parameters",
        ));
    }
    if !catalogued(server, project) {
        return Ok(refusal(404, "not_found", "unknown server project"));
    }
    let source = Box::new(server.pg.export_reader()?);
    Ok(ExportPreparation::Ready(project, source))
}
