//! Typed API operations over the same store used by local commands.
use super::{
    receipts::{self, ReceiptIdentity, ReceiptResponse},
    signatures::AuthenticatedRequest,
    OwnedServer, ServiceError,
};
use crate::{
    model::{Attribution, ListCursor},
    output::{CommandPayload, Envelope, ShowPayload},
    store::Store,
    AppError,
};
use axum::http::{Method, Uri};
use rusqlite::{params, OptionalExtension};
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

fn encode_payload_bytes(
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

pub(crate) fn output(store: &Store, data: CommandPayload) -> Result<Value, AppError> {
    output_with_project(Some(store), data)
}

fn output_with_project(store: Option<&Store>, data: CommandPayload) -> Result<Value, AppError> {
    let (bytes, _) = encode_payload_bytes(
        store.map(|store| store.project_id.to_string()),
        store.and_then(|store| store.project_key.clone()),
        data,
    )?;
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
pub(crate) fn catalogued(server: &OwnedServer, id: Uuid) -> Result<bool, ServiceError> {
    let _catalog = super::timing::Phase::Catalog.start();
    if let Some(pg) = &server.pg {
        return Ok(pg.is_catalogued(id));
    }
    let connection = server
        .catalog_connection
        .lock()
        .map_err(|_| AppError::Database("server catalog connection lock poisoned".into()))?;
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id=?1)",
        [id.to_string()],
        |r| r.get(0),
    )?)
}
/// An earlier negative lookup can become stale while a creator owns the registry.
pub(super) fn missing_guard(
    server: &OwnedServer,
    id: Uuid,
) -> Result<Option<crate::storage::ExclusiveLock>, ServiceError> {
    if catalogued(server, id)? {
        return Ok(None);
    }
    let lock = crate::storage::acquire_exclusive_lock(&server.data_root().join("registry.lock"))?;
    Ok((!catalogued(server, id)?).then_some(lock))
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
) -> Result<Attribution, AppError> {
    auth.apply_identity(&mut attribution);
    attribution.validated_json()?;
    Ok(attribution)
}
fn unique_key(server: &OwnedServer, project: Uuid, key: &str) -> Result<(), AppError> {
    if let Some(pg) = &server.pg {
        return pg.unique_key(project, key);
    }
    if let Some(owner) = crate::keys::find_owner(server.data_root(), key)? {
        if owner.project_id != project {
            return Err(AppError::Conflict(format!(
                "project key {key} is already used by {}",
                owner.project_id
            )));
        }
    }
    Ok(())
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
    if let Some(pg) = &server.pg {
        match request {
            ReadRequest::History {
                id,
                after,
                limit,
                event,
            } => {
                let _query = super::timing::Phase::Query.start();
                let (project_key, data) = pg.history(project, &id, after, limit, event)?;
                return Ok(QueryOutput::Payload {
                    project_id: project.to_string(),
                    project_key,
                    data: Box::new(data),
                });
            }
            ReadRequest::ProjectHistory { after, limit } => {
                let _query = super::timing::Phase::Query.start();
                let (project_key, data) = pg.project_history(project, after, limit)?;
                return Ok(QueryOutput::Payload {
                    project_id: project.to_string(),
                    project_key,
                    data: Box::new(data),
                });
            }
            ReadRequest::ProjectKey => {
                let _query = super::timing::Phase::Query.start();
                let project_key = pg.project_key_direct(project)?;
                return Ok(QueryOutput::Payload {
                    project_id: project.to_string(),
                    project_key: project_key.clone(),
                    data: Box::new(CommandPayload::ProjectKey {
                        project_key,
                        previous_key: None,
                    }),
                });
            }
            ReadRequest::Rules => {
                let _query = super::timing::Phase::Query.start();
                let (project_key, rules) = pg.rules_direct(project)?;
                return Ok(QueryOutput::Payload {
                    project_id: project.to_string(),
                    project_key,
                    data: Box::new(CommandPayload::RulesShow(rules)),
                });
            }
            ReadRequest::Titles { references } => {
                let _query = super::timing::Phase::Query.start();
                return Ok(QueryOutput::Titles(pg.titles(project, references)?));
            }
            other @ ReadRequest::Search { .. } => {
                let _guard = pg.read_project(project)?;
                let mut store = Store::open_pg_projection_readonly(
                    server.data_root(),
                    &project.to_string(),
                    pg.snapshot_epoch(),
                    pg.project_keys(),
                )?;
                let result = query_in_store(server, &mut store, other);
                {
                    let _close = super::timing::Phase::Close.start();
                    drop(store);
                }
                return result;
            }
            other => {
                let _query = super::timing::Phase::Query.start();
                let (project_key, data) = pg.task_read(project, other)?;
                return Ok(QueryOutput::Payload {
                    project_id: project.to_string(),
                    project_key,
                    data: Box::new(data),
                });
            }
        }
    }
    let mut store = Store::open_readonly(server.data_root(), &project.to_string())?;
    let result = query_in_store(server, &mut store, request);
    {
        let _close = super::timing::Phase::Close.start();
        drop(store);
    }
    result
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

fn query_in_store(
    server: &OwnedServer,
    store: &mut Store,
    request: ReadRequest,
) -> Result<QueryOutput, AppError> {
    let query = super::timing::Phase::Query.start();
    let data = match request {
        ReadRequest::Attachments {
            id,
            all,
            after,
            limit,
        } => {
            let id = store.resolve_ref(&id)?;
            if !(1..=100).contains(&limit) {
                return Err(AppError::validation("attachment page limit must be 1-100"));
            }
            let snapshot = store.conn.unchecked_transaction()?;
            let version = snapshot
                .query_row("SELECT version FROM tasks WHERE id=?1", [id], |r| {
                    r.get::<_, u64>(0)
                })
                .optional()?
                .ok_or_else(|| AppError::NotFound(format!("task {id}")))?;
            let mut items =
                crate::attachment::db::list(&snapshot, id, all, after.unwrap_or(0), limit + 1)?;
            let has_more = items.len() > limit;
            items.truncate(limit);
            let next_after = if has_more {
                items.last().map(|a| format!("A{}", a.attachment.id))
            } else {
                None
            };
            snapshot.commit()?;
            CommandPayload::AttachmentList {
                id,
                display_id: store.display_id(id),
                version,
                items,
                has_more,
                next_after,
            }
        }
        ReadRequest::List {
            status,
            after,
            limit,
            label,
            open,
            needs_human,
        } => {
            if open && needs_human {
                return Err(AppError::validation(
                    "open and needs_human cannot be combined",
                ));
            }
            let after = after
                .map(|v| v.parse::<ListCursor>().map_err(AppError::validation))
                .transpose()?;
            let page = store.select_tasks(
                status.as_ref().map(ToString::to_string).as_deref(),
                after,
                limit,
                label.as_deref(),
                open,
                needs_human,
            )?;
            CommandPayload::List {
                items: page.items,
                has_more: page.has_more,
                next_after: page.next_after,
            }
        }
        ReadRequest::Unlocks { offset, limit } => {
            let page = store.unlocks(offset, limit)?;
            CommandPayload::Unlocks {
                items: page.items,
                has_more: page.has_more,
                next_offset: page.next_after,
            }
        }
        ReadRequest::Search {
            text,
            ranked,
            prefix,
            label,
            after,
            offset,
            limit,
        } => {
            if ranked && after.is_some() || !ranked && (prefix || offset != 0) {
                return Err(AppError::validation(
                    "invalid search cursor or prefix combination",
                ));
            }
            if ranked {
                let page = store.search_ranked(&text, prefix, label.as_deref(), offset, limit)?;
                CommandPayload::SearchRanked {
                    items: page.items,
                    has_more: page.has_more,
                    next_offset: page.next_after,
                }
            } else {
                let page = store.search_tasks_with_label(&text, after, limit, label.as_deref())?;
                CommandPayload::Search {
                    items: page.items,
                    has_more: page.has_more,
                    next_after: page.next_after,
                }
            }
        }
        ReadRequest::Show { ids, rules } => {
            let (mut items, rules) =
                store.show_tasks_with_budget(&ids, rules, Some(4 * 1024 * 1024))?;
            let (rule_version, rules) = rules
                .map(|r| (Some(r.version), Some(r.body)))
                .unwrap_or((None, None));
            if items.len() == 1 {
                CommandPayload::Show(ShowPayload {
                    task: items.remove(0),
                    rule_version,
                    rules,
                })
            } else {
                CommandPayload::ShowMany {
                    items,
                    rule_version,
                    rules,
                }
            }
        }
        ReadRequest::History {
            id,
            after,
            limit,
            event,
        } => {
            let id = store.resolve_ref(&id)?;
            let (mut page, selected) = store.history(id, after, limit, event)?;
            if let Some(event) = selected {
                page.items = vec![event];
                page.has_more = false;
                page.next_after = None;
            }
            CommandPayload::History {
                id,
                display_id: store.display_id(id),
                items: page.items,
                has_more: page.has_more,
                next_after: page.next_after,
            }
        }
        ReadRequest::ProjectHistory { after, limit } => {
            let page = store.metadata_history_with_budget(after, limit, Some(4 * 1024 * 1024))?;
            CommandPayload::ProjectHistory {
                items: page.items,
                has_more: page.has_more,
                next_after: page.next_after,
            }
        }
        ReadRequest::Rules => CommandPayload::RulesShow(store.rules_show()?),
        ReadRequest::ProjectKey => CommandPayload::ProjectKey {
            project_key: store.project_key.clone(),
            previous_key: None,
        },
        ReadRequest::Titles { references } => {
            if references.len() > 500 {
                return Err(AppError::validation(
                    "title lookup accepts at most 500 references",
                ));
            }
            let mut by_slot = std::collections::BTreeMap::<Option<String>, Vec<u64>>::new();
            for reference in references {
                let reference =
                    crate::model::parse_task_ref(&reference).map_err(AppError::validation)?;
                if reference.id == 0 || reference.id > i64::MAX as u64 {
                    return Err(AppError::validation("invalid title lookup ID"));
                }
                let key = reference
                    .key
                    .filter(|key| Some(key.as_str()) != store.project_key.as_deref());
                by_slot.entry(key).or_default().push(reference.id);
            }
            let mut titles = std::collections::HashMap::new();
            let mut known_keys = Vec::new();
            if let Some(ids) = by_slot.get(&None) {
                crate::enrich::read_titles_with_budget(
                    &store.conn,
                    ids,
                    &mut titles,
                    &None,
                    Some(4 * 1024 * 1024),
                )?;
            }
            if by_slot.keys().any(Option::is_some) {
                let projects = crate::keys::scan(server.data_root(), false)?;
                for (key, ids) in by_slot.iter().filter(|(key, _)| key.is_some()) {
                    let Some(project) = projects.iter().find(|project| &project.key == key) else {
                        continue;
                    };
                    if !catalogued(server, project.project_id)
                        .map_err(|_| AppError::Database("server catalog is unavailable".into()))?
                    {
                        continue;
                    }
                    let foreign =
                        Store::open_readonly(server.data_root(), &project.project_id.to_string())?;
                    let used = titles.values().map(|title| title.len() as u64).sum::<u64>();
                    crate::enrich::read_titles_with_budget(
                        &foreign.conn,
                        ids,
                        &mut titles,
                        key,
                        Some((4 * 1024 * 1024u64).saturating_sub(used)),
                    )?;
                    if let Some(key) = key {
                        known_keys.push(key.clone());
                    }
                }
            }
            let mut titles = titles
                .into_iter()
                .map(|((key, id), title)| TitleMatch { key, id, title })
                .collect::<Vec<_>>();
            titles.sort_by(|a, b| (&a.key, a.id).cmp(&(&b.key, b.id)));
            return Ok(QueryOutput::Titles(TitlesResult { titles, known_keys }));
        }
        ReadRequest::ViewerTasks { request } => {
            CommandPayload::ViewerTasks(crate::viewer::tasks_in_store(store, request)?)
        }
        ReadRequest::ViewerShow { id } => {
            CommandPayload::ViewerShow(crate::viewer::show_in_store(store, &id)?)
        }
    };
    drop(query);
    Ok(QueryOutput::Payload {
        project_id: store.project_id.to_string(),
        project_key: store.project_key.clone(),
        data: Box::new(data),
    })
}

enum Mutation {
    Detach(u64, DetachAttachments),
    Create(CreateTask),
    Update(u64, UpdateTask),
    Rules(SetRules),
    Key(SetKey),
    ViewerUpdate(ViewerUpdate),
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
            Self::ViewerUpdate(v) => &v.attribution,
            Self::Archive(v) => &v.attribution,
        }
    }
    fn apply(self, store: &mut Store, server: &OwnedServer) -> Result<Value, AppError> {
        let data = match self {
            Self::Detach(id, v) => {
                // receipts::execute refreshed the key while holding the write
                // transaction. A mismatch is a terminal receipt, never a write.
                if let Some(reference) = &v.task_ref {
                    if store.resolve_ref(reference)? != id {
                        return Err(AppError::validation(
                            "task reference does not match the route ID",
                        ));
                    }
                }
                let result = store.detach(id, v.expect_version, &v.attachments)?;
                CommandPayload::AttachmentDetach {
                    id: result.id,
                    display_id: store.display_id(result.id),
                    status: result.status.to_string(),
                    version: result.version,
                    event_id: result.event_id,
                    detached: result.detached,
                    attachment_state: result.attachment_state,
                }
            }
            Self::Create(v) => {
                let deps = v
                    .deps
                    .iter()
                    .map(|s| store.resolve_ref(s))
                    .collect::<Result<_, _>>()?;
                let status = v.status.to_string();
                let (id, version, event_id) = store.create_task_with_priority_labels(
                    &v.title, &v.body, v.status, deps, v.labels, v.priority,
                )?;
                CommandPayload::Create {
                    id,
                    display_id: store.display_id(id),
                    status,
                    version,
                    event_id,
                }
            }
            Self::Update(id, mut v) => {
                if store.resolve_ref(&v.task_ref)? != id {
                    return Err(AppError::validation(
                        "task reference does not match the route ID",
                    ));
                }
                if let Some(refs) = v.dependency_refs {
                    if v.changes.deps.is_some() || v.changes.clear_deps {
                        return Err(AppError::validation("conflicting dependency changes"));
                    }
                    v.changes.deps = Some(
                        refs.iter()
                            .map(|s| store.resolve_ref(s))
                            .collect::<Result<_, _>>()?,
                    );
                }
                let ((id, status, version, event_id), task_state) =
                    store.update_task_with_state(id, v.expect_version, v.changes)?;
                CommandPayload::Update {
                    id,
                    display_id: store.display_id(id),
                    status: status.to_string(),
                    version,
                    event_id,
                    task_state,
                }
            }
            Self::Rules(v) => CommandPayload::RulesSet {
                version: store.rules_set(&v.body, v.expect_version)?,
            },
            Self::Key(v) => {
                let key = crate::model::parse_project_key(&v.project_key)
                    .map_err(AppError::validation)?;
                unique_key(server, store.project_id, &key)?;
                let previous_key = store.set_project_key(&key)?;
                CommandPayload::ProjectKey {
                    project_key: Some(key),
                    previous_key: Some(previous_key),
                }
            }
            Self::ViewerUpdate(v) => {
                CommandPayload::ViewerUpdate(crate::viewer::update_in_store(store, v.request)?)
            }
            Self::Archive(v) => {
                CommandPayload::ViewerArchive(crate::viewer::ViewerArchivePayload {
                    protocol_version: crate::viewer::PROTOCOL_VERSION,
                    archived_at_ms: store.set_archive(v.archived)?,
                })
            }
        };
        output(store, data)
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
    let prepared: Result<CreateProject, AppError> =
        parse(bytes).and_then(|mut request: CreateProject| {
            request.attribution = context(auth, request.attribution)?;
            if request.name.trim().is_empty() || request.name.len() > 1024 {
                return Err(AppError::validation(
                    "project name must contain 1-1024 bytes",
                ));
            }
            Ok(request)
        });
    let attribution = match &prepared {
        Ok(v) => v.attribution.clone(),
        Err(_) => context(auth, Attribution::default())?,
    };
    let id = identity(auth, method, uri)?;
    let canonical = canonical(bytes)?;
    let _lock = crate::storage::acquire_exclusive_lock(&server.data_root().join("registry.lock"))?;
    let write_guard = match &server.pg {
        Some(pg) => Some(pg.write_project(project, true)?),
        None => None,
    };
    let mut store = if let Some(pg) = &server.pg {
        Store::open_pg_projection_rw(
            server.data_root(),
            &project.to_string(),
            pg.snapshot_epoch(),
            pg.project_keys(),
        )?
    } else {
        crate::store::prepare_server_project(server.data_root(), &project, &attribution)?;
        Store::open_rw(server.data_root(), &project.to_string())?
    };
    store.set_attribution(&attribution)?;
    let result = receipts::execute_hosted(server.pg.as_ref(), store, &id, &canonical, |store| {
        let request = prepared?;
        let key = request
            .project_key
            .as_deref()
            .map(crate::model::parse_project_key)
            .transpose()
            .map_err(AppError::validation)?;
        if let Some(key) = &key {
            unique_key(server, request.project_id, key)?;
        }
        store.complete_server_project_creation(&request.name, key.as_deref())?;
        let mut value = output(
            store,
            CommandPayload::Init {
                project_id: store.project_id.to_string(),
                project_key: key,
                db_path: format!("server:{}", server.server_id()),
            },
        )?;
        value["catalog_name"] = json!(request.name);
        Ok(value)
    })?;
    if let (Some(pg), Some(guard)) = (&server.pg, &write_guard) {
        pg.refresh_project_size(project, guard);
    }
    if result.status == 200 && server.pg.is_none() {
        let name = result
            .body
            .get("catalog_name")
            .and_then(Value::as_str)
            .ok_or(ServiceError::Validation("damaged project creation receipt"))?;
        let conn = server.connect()?;
        conn.execute("INSERT INTO projects(project_id,name) VALUES(?1,?2) ON CONFLICT(project_id) DO NOTHING",params![project.to_string(),name])?;
        let published: String = conn.query_row(
            "SELECT name FROM projects WHERE project_id=?1",
            [project.to_string()],
            |r| r.get(0),
        )?;
        if published != name {
            return Err(ServiceError::Validation(
                "project catalog disagrees with its creation receipt",
            ));
        }
    }
    Ok(result)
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
    if let Some(pg) = &server.pg {
        return Ok(ReceiptResponse {
            receipt: None,
            status: 200,
            body: pg.projects_page(&after, limit)?,
        });
    }
    let conn = server.connect()?;
    let mut stmt = conn.prepare(
        "SELECT project_id,name FROM projects WHERE project_id>?1 ORDER BY project_id LIMIT ?2",
    )?;
    let mut rows = stmt
        .query_map(params![after, limit + 1], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let has_more = rows.len() > limit;
    if has_more {
        rows.pop();
    }
    let mut items = Vec::new();
    for (id, name) in rows {
        let store = Store::open_readonly(server.data_root(), &id)?;
        let (tasks, open): (u64, u64) = store.conn.query_row(
            "SELECT count(*),coalesce(sum(status NOT IN ('done','cancelled')),0) FROM tasks",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        items.push(json!({"project_id":id,"name":name,"project_key":store.project_key,"task_count":tasks,"open_count":open}));
    }
    let next_after = items.last().and_then(|v| v.get("project_id")).cloned();
    Ok(ReceiptResponse {
        receipt: None,
        status: 200,
        body: json!({"items":items,"has_more":has_more,"next_after":next_after}),
    })
}

fn viewer_projects_payload(
    server: &OwnedServer,
    bytes: &[u8],
) -> Result<Result<CommandPayload, AppError>, ServiceError> {
    let input: ViewerProjectsRequest = match parse(bytes) {
        Ok(input) => input,
        Err(error) => return Ok(Err(error)),
    };
    if input.root_matches.len() > 10_000 {
        return Ok(Err(AppError::validation("too many root matches")));
    }
    if let Some(pg) = &server.pg {
        let snapshots = match pg.viewer_projects_snapshots() {
            Ok(s) => s,
            Err(e) => return Ok(Err(e)),
        };
        return Ok(crate::viewer::projects_from_pg_snapshots(
            input.request,
            snapshots,
            &input.root_matches,
        )
        .map(CommandPayload::ViewerProjects));
    }
    let conn = server.connect()?;
    let mut statement =
        conn.prepare("SELECT project_id,name FROM projects ORDER BY project_id LIMIT 10001")?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut catalog = Vec::new();
    for row in rows {
        let (id, name) = row?;
        let id = Uuid::parse_str(&id)
            .map_err(|_| ServiceError::Validation("invalid server catalog project UUID"))?;
        catalog.push((id, name));
    }
    Ok(crate::viewer::projects_in_store(
        server.data_root(),
        input.request,
        catalog,
        &input.root_matches,
    )
    .map(CommandPayload::ViewerProjects))
}

fn viewer_projects(server: &OwnedServer, bytes: &[u8]) -> Result<ReceiptResponse, ServiceError> {
    let payload = viewer_projects_payload(server, bytes)?;
    response(payload.and_then(|p| output_with_project(None, p)))
}

fn viewer_projects_encoded(
    server: &OwnedServer,
    bytes: &[u8],
) -> Result<EncodedReply, ServiceError> {
    let payload = viewer_projects_payload(server, bytes)?;
    encoded_result(payload.and_then(|p| encode_payload_bytes(None, None, p)))
}

/// Capability and viewer operation advertisements share the C1 remote source
/// and the process-isolated compatibility hook.
fn remote_attachment_operations() -> &'static [&'static str] {
    #[cfg(feature = "test-hooks")]
    if std::env::var_os("TASKS_TEST_NO_ATTACHMENTS_CAPABILITY").is_some() {
        return &[];
    }
    crate::attachment::command::viewer_operations(
        crate::attachment::command::AttachmentBackend::Remote,
    )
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
            if missing_guard(server, project)?.is_some() {
                return Ok(EncodedReply::Structured(response(Err(not_found()))?));
            }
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
    if let Some(pg) = &server.pg {
        if matches!(uri.path(), "/v1/directory" | "/v1/report" | "/v1/links")
            || uri.path().starts_with("/v1/links/")
        {
            return super::directory::handle(pg, auth, method, uri, bytes);
        }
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
        ];
        if server.pg.is_some() {
            capabilities.extend(["task-links-v1", "cross-project-report-v1"]);
        }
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
        let mut info =
            crate::viewer::info_for_backend(crate::attachment::command::AttachmentBackend::Remote);
        info.operations.retain(|op| !op.starts_with("attachment-"));
        info.operations
            .extend_from_slice(remote_attachment_operations());
        let result =
            output_with_project(None, CommandPayload::ViewerInfo(info)).map(|mut value| {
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
    if let Some(_guard) = missing_guard(server, project)? {
        if super::signatures::is_mutation(method, uri) {
            // Keep a terminal missing-project refusal under the same UUID, so
            // a later project creation cannot turn its replay into a write.
            let attribution = context(auth, Attribution::default())?;
            if let Some(pg) = &server.pg {
                let write_guard = pg.write_project(project, true)?;
                let store = Store::open_pg_projection_rw(
                    server.data_root(),
                    &project.to_string(),
                    pg.snapshot_epoch(),
                    pg.project_keys(),
                )?;
                let reply = receipts::execute_hosted(
                    Some(pg),
                    store,
                    &identity(auth, method, uri)?,
                    &canonical(bytes)?,
                    |_| Err(not_found()),
                )?;
                pg.refresh_project_size(project, &write_guard);
                return Ok(reply);
            }
            crate::store::prepare_server_project(server.data_root(), &project, &attribution)?;
            let store = Store::open_rw(server.data_root(), &project.to_string())?;
            return Ok(receipts::execute_hosted(
                None,
                store,
                &identity(auth, method, uri)?,
                &canonical(bytes)?,
                |_| Err(not_found()),
            )?);
        }
        return response(Err(not_found()));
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
        ("PATCH", 6, "viewer") if parts[5] == "update" => parse(bytes).map(Mutation::ViewerUpdate),
        ("PUT", 5, "archive") => parse(bytes).map(Mutation::Archive),
        _ => return response(Err(AppError::NotFound("unknown API route".into()))),
    };
    let attribution = prepared
        .as_ref()
        .ok()
        .map(|v| context(auth, v.attribution().clone()))
        .transpose();
    let id = identity(auth, method, uri)?;
    let canonical = canonical(bytes)?;
    let _key_lock = if parts[4] == "key" {
        Some(crate::storage::acquire_exclusive_lock(
            &server.data_root().join("registry.lock"),
        )?)
    } else {
        None
    };
    let write_guard = match &server.pg {
        Some(pg) => Some(pg.write_project(project, false)?),
        None => None,
    };
    let mut store = if let Some(pg) = &server.pg {
        Store::open_pg_projection_rw(
            server.data_root(),
            &project.to_string(),
            pg.snapshot_epoch(),
            pg.project_keys(),
        )?
    } else {
        Store::open_rw(server.data_root(), &project.to_string())?
    };
    let attribution = match attribution {
        Ok(Some(v)) => {
            store.set_attribution(&v)?;
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    };
    let reply = receipts::execute_hosted(server.pg.as_ref(), store, &id, &canonical, |store| {
        attribution?;
        prepared?.apply(store, server)
    })?;
    if let (Some(pg), Some(guard)) = (&server.pg, &write_guard) {
        pg.refresh_project_size(project, guard);
    }
    Ok(reply)
}

pub(crate) enum ExportPreparation {
    Ready(Box<Store>, Option<super::postgres::ProjectReadGuard>),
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
    if !catalogued(server, project)? {
        return Ok(refusal(404, "not_found", "unknown server project"));
    }
    if let Some(pg) = &server.pg {
        let guard = pg.read_project(project)?;
        let store = Store::open_pg_projection_readonly(
            server.data_root(),
            &project.to_string(),
            pg.snapshot_epoch(),
            pg.project_keys(),
        )?;
        return Ok(ExportPreparation::Ready(Box::new(store), Some(guard)));
    }
    Ok(ExportPreparation::Ready(
        Box::new(Store::open_readonly(
            server.data_root(),
            &project.to_string(),
        )?),
        None,
    ))
}
