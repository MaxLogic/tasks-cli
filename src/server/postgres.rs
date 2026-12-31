//! PostgreSQL owns all hosted reads and mutations. The leased session
//! serializes changes. Export readers import its snapshot for bounded streaming.
mod export;
mod history;
mod readers;
mod reads;
mod schema;
mod search;
mod validation;
mod writes;
use super::{
    attachments::Download,
    receipts::{ReceiptIdentity, ReceiptResponse},
    OwnedServer, Registration, ServiceError,
};
use crate::{
    attachment::frame,
    model::{render_keyed_task_id, AttachmentRecord, AttachmentSummary},
    remote::protocol::{TitleMatch, TitlesResult},
    viewer::ProjectStats,
    AppError,
};
use postgres::{types::Type, Client, NoTls, Statement, Transaction};
pub(super) use readers::Reader;
pub use schema::{initialize, migrate};
use serde_json::{json, Value as JsonValue};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, RwLock},
};
use uuid::Uuid;
pub(super) use writes::commit_write;

type Result<T> = std::result::Result<T, AppError>;
type ViewerProjectSnapshot = (String, String, ProjectStats, Option<i64>);

fn bad(message: &str) -> AppError {
    AppError::Database(message.to_owned())
}
impl From<postgres::Error> for AppError {
    fn from(e: postgres::Error) -> Self {
        if let Some(db) = e.as_db_error() {
            eprintln!(
                "PostgreSQL SQLSTATE {} in {}",
                db.code().code(),
                db.table().unwrap_or("statement")
            );
        }
        bad("PostgreSQL operation failed; check the authority and connection")
    }
}

// All CTEs see the pre-delete snapshot. Subtract just the expired range
// (including a matching nonce being reused), without scanning all live nonces.
const CONSUME_NONCE_SQL: &str = "
WITH pruned AS (
  DELETE FROM replay_nonces
  WHERE expires < $4 AND NOT (credential_id = $1 AND nonce = $2)
),
cred AS (
  SELECT 1 AS ok FROM credentials WHERE credential_id = $1 AND revoked = 0 FOR SHARE
),
occupied AS (
  SELECT coalesce(sum(entries),0)::bigint AS total,
         coalesce(max(entries) FILTER (WHERE credential_id=$1),0) AS per_cred
  FROM replay_usage
),
expired AS (
  SELECT count(*) AS total, count(*) FILTER (WHERE credential_id=$1) AS per_cred
  FROM replay_nonces WHERE expires<$4
),
counts AS (
  SELECT occupied.total-expired.total AS total, occupied.per_cred-expired.per_cred AS per_cred
  FROM occupied, expired
),
ins AS (
  INSERT INTO replay_nonces(credential_id, nonce, expires)
  SELECT $1, $2, $3
  FROM cred, counts
  WHERE counts.total < 65536 AND counts.per_cred < 4096
  ON CONFLICT (credential_id, nonce) DO UPDATE
    SET expires = EXCLUDED.expires
    WHERE replay_nonces.expires < $4
  RETURNING 1 AS ok
)
SELECT
  EXISTS(SELECT 1 FROM cred) AS active,
  (SELECT total >= 65536 OR per_cred >= 4096 FROM counts) AS full,
  EXISTS(SELECT 1 FROM ins) AS inserted";

const RECEIPT_LOOKUP_SQL: &str =
    "SELECT actor_id,installation_id,route,payload_sha256,status,response_json
     FROM mutation_receipts WHERE project_id=$1 AND request_id=$2";

pub(super) struct PgConn {
    pub(super) client: Client,
    consume_stmt: Statement,
    receipt_lookup_stmt: Statement,
    queries: HashMap<&'static str, Statement>,
}

impl PgConn {
    fn new(mut client: Client) -> Result<Self> {
        let consume_stmt = client.prepare(CONSUME_NONCE_SQL)?;
        let receipt_lookup_stmt = client.prepare(RECEIPT_LOOKUP_SQL)?;
        Ok(Self {
            client,
            consume_stmt,
            receipt_lookup_stmt,
            queries: HashMap::new(),
        })
    }

    fn admission_error(&mut self, error: postgres::Error) -> ServiceError {
        // The synchronous driver can return a FATAL response before is_closed()
        // reflects the disconnect. Probe only after a failed admission query.
        // Never repeat the query or dispatch a request with an uncertain nonce.
        if self.client.is_closed() || self.client.check_connection().is_err() {
            lease_lost();
        }
        error.into()
    }

    pub(super) fn cached_query(&mut self, key: &'static str, sql: &str) -> Result<Statement> {
        if let Some(stmt) = self.queries.get(key) {
            return Ok(stmt.clone());
        }
        let stmt = self.client.prepare(sql)?;
        self.queries.insert(key, stmt.clone());
        Ok(stmt)
    }
}

pub struct Authority {
    config: zeroize::Zeroizing<String>,
    server_id: Uuid,
    readers: Arc<readers::Readers>,
    conn: Mutex<PgConn>,
    snapshot_epoch: String,
    credentials: RwLock<HashMap<Uuid, Registration>>,
    catalog: RwLock<HashSet<Uuid>>,
}

fn lease_lost() -> ! {
    // Let the supervisor reacquire the lease and reload current credentials
    // and the project catalogue. Never reconnect under the old identity.
    eprintln!("PostgreSQL session closed; restart required");
    std::process::exit(5);
}

impl Authority {
    pub(super) fn lock_conn(&self) -> Result<MutexGuard<'_, PgConn>> {
        let guard = self
            .conn
            .lock()
            .map_err(|_| bad("authority connection unavailable"))?;
        if guard.client.is_closed() {
            lease_lost();
        }
        Ok(guard)
    }

    pub(crate) fn is_catalogued(&self, id: Uuid) -> bool {
        self.catalog
            .read()
            .map(|set| set.contains(&id))
            .unwrap_or(false)
    }

    pub(crate) fn mark_catalogued(&self, id: Uuid) {
        if let Ok(mut set) = self.catalog.write() {
            set.insert(id);
        }
    }

    pub(crate) fn snapshot_epoch(&self) -> String {
        self.snapshot_epoch.clone()
    }
}

fn connect(file: &Path) -> Result<Client> {
    let config = zeroize::Zeroizing::new(std::fs::read_to_string(file)?);
    leased_session(&config)
}

fn session(config: &str) -> Result<Client> {
    let mut settings = config.trim().parse::<postgres::Config>()?;
    if settings.get_connect_timeout().is_none() {
        settings.connect_timeout(std::time::Duration::from_secs(5));
    }
    let mut db = settings.connect(NoTls)?;
    db.batch_execute(
        "SET synchronous_commit=on; SET lock_timeout='10s'; SET statement_timeout='120s'",
    )?;
    if !db
        .query_one(
            "SELECT current_setting('server_version_num')::integer >= 190000",
            &[],
        )?
        .get::<_, bool>(0)
    {
        return Err(bad("PostgreSQL 19 or later is required"));
    }
    // Pin resolution to the configured authority schema. A missing table must
    // never fall through to an unrelated schema on the login's search path.
    let schema: Option<String> = db
        .query_one(
            "SELECT CASE WHEN current_schema() IS NOT NULL THEN
                    set_config('search_path',quote_ident(current_schema()),false) END",
            &[],
        )?
        .get(0);
    if schema.is_none() {
        return Err(bad("no accessible PostgreSQL authority schema"));
    }
    Ok(db)
}

fn leased_session(config: &str) -> Result<Client> {
    let mut db = session(config)?;
    if !db
        .query_one("SELECT pg_try_advisory_lock(784182719031)", &[])?
        .get::<_, bool>(0)
    {
        return Err(bad("another tasks authority holds the PostgreSQL lease"));
    }
    Ok(db)
}

/// Startup validates an already initialized authority. Only the identity,
/// published UUIDs and active registrations are retained between requests.
pub fn open(file: &Path) -> std::result::Result<OwnedServer, ServiceError> {
    let config = zeroize::Zeroizing::new(std::fs::read_to_string(file)?);
    let mut db = leased_session(&config)?;
    let id = schema::check(&mut db)?;
    let mut catalog = HashSet::new();
    for row in db.query("SELECT project_id FROM projects", &[])? {
        let project = Uuid::parse_str(row.try_get(0)?).map_err(|_| bad("invalid project UUID"))?;
        catalog.insert(project);
    }
    let mut credentials = HashMap::new();
    for row in db.query(
        "SELECT public_key,actor_id,actor_name,installation_id,installation_name,credential_id FROM credentials WHERE revoked=0",
        &[],
    )? {
        let credential=Uuid::parse_str(row.try_get(5)?).map_err(|_|bad("invalid credential UUID"))?;
        credentials.insert(credential,registration(&row)?);
    }
    Ok(OwnedServer {
        id,
        pg: Authority {
            config,
            server_id: id,
            readers: Arc::new(readers::Readers::new()),
            conn: Mutex::new(PgConn::new(db)?),
            // Cursors survive ordinary requests but never an authority restart.
            snapshot_epoch: Uuid::new_v4().to_string(),
            credentials: RwLock::new(credentials),
            catalog: RwLock::new(catalog),
        },
    })
}

impl From<postgres::Error> for ServiceError {
    fn from(e: postgres::Error) -> Self {
        Self::Storage(e.into())
    }
}

impl Authority {
    pub fn credential(&self, id: Uuid) -> std::result::Result<Registration, ServiceError> {
        if let Ok(map) = self.credentials.read() {
            if let Some(reg) = map.get(&id) {
                return Ok(reg.clone());
            }
        }
        let mut pg = self.lock_conn()?;
        let stmt = pg.cached_query(
            "credential_lookup",
            "SELECT public_key,actor_id,actor_name,installation_id,installation_name
             FROM credentials WHERE credential_id=$1 AND revoked=0",
        )?;
        let row = pg
            .client
            .query_opt(&stmt, &[&id.to_string()])
            .map_err(|error| pg.admission_error(error))?
            .ok_or(ServiceError::Unauthorized("unknown or revoked credential"))?;
        let reg = registration(&row)?;
        if let Ok(mut map) = self.credentials.write() {
            map.insert(id, reg.clone());
        }
        Ok(reg)
    }

    pub fn consume(
        &self,
        id: Uuid,
        nonce: &str,
        expires: i64,
        now: i64,
    ) -> std::result::Result<(), ServiceError> {
        let id_str = id.to_string();
        let cutoff = now.saturating_sub(30);
        let mut pg = self.lock_conn()?;
        let stmt = pg.consume_stmt.clone();
        let row = pg
            .client
            .query_one(&stmt, &[&id_str, &nonce, &expires, &cutoff])
            .map_err(|error| pg.admission_error(error))?;
        let active: bool = row.get(0);
        let full: bool = row.get(1);
        let inserted: bool = row.get(2);
        if !active {
            if let Ok(mut map) = self.credentials.write() {
                map.remove(&id);
            }
            return Err(ServiceError::Unauthorized("unknown or revoked credential"));
        }
        if full {
            return Err(ServiceError::Capacity);
        }
        if !inserted {
            return Err(ServiceError::Unauthorized(
                "nonce was already used; sign a fresh request",
            ));
        }
        Ok(())
    }

    pub(super) fn lookup_receipt(
        &self,
        project: Uuid,
        identity: &ReceiptIdentity,
        payload_sha256: &str,
    ) -> Result<Option<ReceiptResponse>> {
        let mut pg = self.lock_conn()?;
        let stmt = pg.receipt_lookup_stmt.clone();
        Self::prior_receipt(
            &mut pg.client,
            &stmt,
            &project.to_string(),
            identity,
            payload_sha256,
        )
    }

    fn prior_receipt(
        db: &mut impl postgres::GenericClient,
        stmt: &Statement,
        pid: &str,
        identity: &ReceiptIdentity,
        payload_sha256: &str,
    ) -> Result<Option<ReceiptResponse>> {
        let row = db.query_opt(stmt, &[&pid, &identity.request_id.to_string()])?;
        let Some(row) = row else {
            return Ok(None);
        };
        let actor: &str = row.get(0);
        let installation: &str = row.get(1);
        let route: &str = row.get(2);
        let digest: &str = row.get(3);
        let status: u16 = row.get::<_, i64>(4) as u16;
        let body: &str = row.get(5);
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
            body: serde_json::from_str(body)?,
            receipt: Some(crate::remote::protocol::RequestReceipt {
                request_id: identity.request_id,
                route: identity.route.clone(),
                payload_sha256: digest.to_owned(),
                status,
            }),
        }))
    }

    pub(super) fn projects_page(&self, after: &str, limit: usize) -> Result<JsonValue> {
        let fetch = (limit + 1) as i64;
        let mut rows = self.read_rows(
            "WITH page AS (
               SELECT c.project_id, c.name, p.project_key
               FROM projects c
               JOIN project p USING (project_id)
               WHERE c.project_id > $1
               ORDER BY c.project_id
               LIMIT $2
             ),
             task_counts AS (
               SELECT t.project_id,
                      count(*) AS total,
                      count(*) FILTER (WHERE t.status NOT IN ('done','cancelled')) AS open
               FROM tasks t
               WHERE t.project_id IN (SELECT project_id FROM page)
               GROUP BY t.project_id
             )
             SELECT page.project_id, page.name, page.project_key,
                    COALESCE(tc.total, 0), COALESCE(tc.open, 0)
             FROM page
             LEFT JOIN task_counts tc USING (project_id)
             ORDER BY page.project_id",
            &[(&after, Type::TEXT), (&fetch, Type::INT8)],
        )?;
        let has_more = rows.len() > limit;
        if has_more {
            rows.pop();
        }
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let id: &str = row.get(0);
            let name: &str = row.get(1);
            let key: Option<&str> = row.get(2);
            let tasks: i64 = row.get(3);
            let open: i64 = row.get(4);
            items.push(json!({
                "project_id": id,
                "name": name,
                "project_key": key,
                "task_count": tasks as u64,
                "open_count": open as u64,
            }));
        }
        let next_after = items.last().and_then(|v| v.get("project_id")).cloned();
        Ok(json!({"items": items, "has_more": has_more, "next_after": next_after}))
    }

    pub(super) fn project_key_direct(&self, project: Uuid) -> Result<Option<String>> {
        let pid = project.to_string();
        let mut pg = self.lock_conn()?;
        let stmt = pg.cached_query(
            "project_key_by_id",
            "SELECT project_key FROM project WHERE project_id = $1",
        )?;
        Ok(pg.client.query_opt(&stmt, &[&pid])?.and_then(|r| r.get(0)))
    }

    pub(super) fn rules_direct(
        &self,
        project: Uuid,
    ) -> Result<(Option<String>, crate::model::RuleRecord)> {
        let pid = project.to_string();
        let mut pg = self.lock_conn()?;
        let stmt = pg.cached_query(
            "project_rules_by_id",
            "SELECT project_key, rules_version, rules_markdown FROM project WHERE project_id = $1",
        )?;
        let row = pg
            .client
            .query_opt(&stmt, &[&pid])?
            .ok_or_else(|| AppError::NotFound("unknown server project".into()))?;
        let key: Option<String> = row.get(0);
        let version = row.get::<_, i64>(1) as u64;
        let body = String::from_utf8(row.get::<_, Vec<u8>>(2))
            .map_err(|_| bad("stored rules markdown is not UTF-8"))?;
        Ok((key, crate::model::RuleRecord { version, body }))
    }

    pub(super) fn viewer_projects_snapshots(&self) -> Result<Vec<ViewerProjectSnapshot>> {
        let rows = self.read_rows(
            "WITH task_stats AS (
               SELECT project_id,
                      count(*) AS total,
                      count(*) FILTER (WHERE status NOT IN ('done','cancelled')) AS open,
                      count(*) FILTER (WHERE status = 'blocked') AS blocked,
                      count(*) FILTER (WHERE status = 'done') AS done,
                      count(*) FILTER (WHERE status = 'cancelled') AS cancelled,
                      min(created_ms) AS started_ms,
                      max(updated_ms) AS last_write_ms
               FROM tasks
               GROUP BY project_id
             )
             SELECT c.project_id, c.name, p.project_key,
                    COALESCE(ts.total, 0), COALESCE(ts.open, 0), COALESCE(ts.blocked, 0),
                    COALESCE(ts.done, 0), COALESCE(ts.cancelled, 0),
                    ts.started_ms, ts.last_write_ms,
                    CASE
                      WHEN a.state->>'archived_at_ms' IS NOT NULL
                       AND (a.state->>'task_event_watermark')::bigint >=
                           (SELECT COALESCE(max(event_id), 0) FROM events e WHERE e.project_id = c.project_id)
                      THEN (a.state->>'archived_at_ms')::bigint
                      ELSE NULL
                    END AS archived_at_ms
             FROM projects c
             JOIN project p USING (project_id)
             LEFT JOIN task_stats ts USING (project_id)
             LEFT JOIN LATERAL (
               SELECT snapshot_json::json AS state
               FROM metadata_events m
               WHERE m.project_id = c.project_id AND m.operation = 'viewer-archive'
               ORDER BY m.event_id DESC LIMIT 1
             ) a ON true
             ORDER BY c.project_id
             LIMIT 10001",
            &[],
        )?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let project_id: String = row.get(0);
            let name: String = row.get(1);
            let project_key: Option<String> = row.get(2);
            let total = row.get::<_, i64>(3) as u64;
            let open = row.get::<_, i64>(4) as u64;
            let blocked = row.get::<_, i64>(5) as u64;
            let done = row.get::<_, i64>(6) as u64;
            let cancelled = row.get::<_, i64>(7) as u64;
            let started_ms: Option<i64> = row.get(8);
            let last_write_ms: Option<i64> = row.get(9);
            let archived_at_ms: Option<i64> = row.get(10);
            let remaining = total.saturating_sub(cancelled);
            let progress_percent = if remaining == 0 {
                None
            } else {
                Some(100.0 * done as f64 / remaining as f64)
            };
            let stats = ProjectStats {
                total,
                open,
                blocked,
                done,
                cancelled,
                started_ms,
                last_write_ms,
                progress_percent,
                project_key,
            };
            out.push((project_id, name, stats, archived_at_ms));
        }
        Ok(out)
    }

    pub(super) fn titles(
        &self,
        own_project: Uuid,
        references: Vec<String>,
    ) -> Result<TitlesResult> {
        if references.len() > 500 {
            return Err(AppError::validation(
                "title lookup accepts at most 500 references",
            ));
        }
        let mut keys = Vec::with_capacity(references.len());
        let mut ids = Vec::with_capacity(references.len());
        for raw in references {
            let reference = crate::model::parse_task_ref(&raw).map_err(AppError::validation)?;
            if reference.id == 0 || reference.id > i64::MAX as u64 {
                return Err(AppError::validation("invalid title lookup ID"));
            }
            keys.push(reference.key);
            ids.push(reference.id as i64);
        }

        // Resolve the whole batch in one snapshot, including known projects
        // with no matching task. Bare IDs and the project's own key coincide.
        let rows = self.read_rows(
            r#"WITH targets AS (
                     SELECT DISTINCT CASE WHEN r.key IS NULL THEN $1 ELSE p.project_id END pid,
                                     r.id
                     FROM unnest($2, $3) AS r(key,id)
                     LEFT JOIN project p ON p.project_key=r.key
                   )
                   SELECT CASE WHEN x.pid<>$1 THEN p.project_key END COLLATE "C" AS foreign_key,
                          x.id, t.title
                   FROM targets x JOIN projects c ON c.project_id=x.pid
                   JOIN project p ON p.project_id=x.pid
                   LEFT JOIN tasks t ON t.project_id=x.pid AND t.id=x.id
                   ORDER BY foreign_key NULLS FIRST, x.id"#,
            &[
                (&own_project.to_string(), Type::TEXT),
                (&keys, Type::TEXT_ARRAY),
                (&ids, Type::INT8_ARRAY),
            ],
        )?;
        let mut known_keys = Vec::new();
        let mut titles = Vec::with_capacity(rows.len());
        let mut used = 0;
        for row in rows {
            let key: Option<String> = row.try_get(0)?;
            if let Some(ref k) = key {
                if known_keys.last() != Some(k) {
                    known_keys.push(k.clone());
                }
            }
            if let Some(title) = row.try_get::<_, Option<String>>(2)? {
                used += title.len();
                if used > 4 * 1024 * 1024 {
                    return Err(AppError::ResponseLimit(
                        "title lookup exceeds the response budget; request fewer references".into(),
                    ));
                }
                titles.push(TitleMatch {
                    key,
                    id: row.try_get::<_, i64>(1)? as u64,
                    title,
                });
            }
        }
        Ok(TitlesResult { titles, known_keys })
    }

    fn resolve_ref_pg(
        db: &mut impl postgres::GenericClient,
        project: Uuid,
        own_key: Option<&str>,
        raw: &str,
    ) -> Result<u64> {
        let reference = crate::model::parse_task_ref(raw).map_err(AppError::Validation)?;
        let foreign_key = match reference.resolve(own_key) {
            Ok(id) => return Ok(id),
            Err(key) => key,
        };
        let formatted = render_keyed_task_id(Some(&foreign_key), reference.id);
        let own_form = own_key.unwrap_or("T");
        let owner = db.query_typed_opt(
            "SELECT p.project_id, c.name FROM project p JOIN projects c USING(project_id) WHERE p.project_key = $1",
            &[(&foreign_key, Type::TEXT)],
        )?;
        Err(match owner {
            Some(row) => {
                let pid: String = row.try_get(0)?;
                let label: String = row.try_get(1)?;
                AppError::NotFound(format!(
                    "{formatted} belongs to project {label} ({pid}, no bound root), not to this project {project} (IDs {own_form}-N); dependencies stay within one project. Run the command in that project's root or pass --project {pid}"
                ))
            }
            None => AppError::NotFound(format!(
                "{formatted}: no project has key {foreign_key}; this project {project} uses {own_form}-N IDs"
            )),
        })
    }

    pub(super) fn download_attachment(
        &self,
        project: Uuid,
        task: u64,
        attachment_id: u64,
        task_ref: Option<&str>,
    ) -> Result<Download> {
        let pid = project.to_string();
        let row = self.download_reader()?.run(|reader| {
            let mut tx = reader.transaction()?;
            let row = tx
                .query_typed_opt(
                    "SELECT p.project_key, a.attachment_id, a.name, a.kind, a.media_type,
                        b.original_size, b.stored_size, b.content_sha256,
                        a.added_ms, a.detached_ms, b.envelope
                 FROM project p JOIN projects USING(project_id)
                 LEFT JOIN task_attachments a
                   ON a.project_id = p.project_id AND a.task_id = $2 AND a.attachment_id = $3
                 LEFT JOIN attachment_blobs b
                   ON b.project_id = a.project_id AND b.blob_id = a.blob_id
                 WHERE p.project_id = $1",
                    &[
                        (&pid, Type::TEXT),
                        (&reads::integer(task)?, Type::INT8),
                        (&reads::integer(attachment_id)?, Type::INT8),
                    ],
                )?
                .ok_or_else(|| AppError::NotFound("unknown server project".into()))?;
            if let Some(reference) = task_ref {
                if Self::resolve_ref_pg(&mut tx, project, row.try_get(0)?, reference)? != task {
                    return Err(AppError::validation(
                        "task reference does not match the route ID",
                    ));
                }
            }
            tx.commit()?;
            Ok(row)
        })?;
        let project_key: Option<String> = row.try_get(0)?;
        let Some(aid) = row.try_get::<_, Option<i64>>(1)? else {
            return Err(AppError::NotFound(format!(
                "attachment A{attachment_id} does not belong to task {task}"
            )));
        };
        let aid = aid as u64;
        let record = AttachmentRecord {
            attachment: AttachmentSummary {
                id: aid,
                display_id: format!("A{aid}"),
                name: row.try_get(2)?,
                kind: row.try_get(3)?,
                media_type: row.try_get(4)?,
                original_size: row.try_get::<_, i64>(5)? as u64,
                stored_size: row.try_get::<_, i64>(6)? as u64,
                sha256: row.try_get(7)?,
                added_ms: row.try_get(8)?,
            },
            detached_ms: row.try_get(9)?,
        };
        let envelope: &[u8] = row.try_get("envelope")?;
        let context = task_ref.map(|_| frame::DownloadContext {
            id_key: project_key,
            detached_ms: record.detached_ms,
        });
        let metadata = frame::DownloadMetadata {
            format: 1,
            project_id: project,
            task_id: task,
            attachment: record.attachment,
            context,
        };
        let prefix = frame::download(&metadata, &[])?;
        if envelope.len() > frame::MAX_DOWNLOAD_BYTES.saturating_sub(prefix.len()) {
            return Err(AppError::validation(
                "attachment download exceeds its frame bound",
            ));
        }
        Ok(Download {
            metadata,
            prefix,
            envelope: axum::body::Bytes::from_owner(StoredEnvelope(row)),
        })
    }
}

// The immutable row owns the bytea buffer. Its non-null type and length
// were checked above, before starting the HTTP response. Sharing slices
// avoids a second full copy of each download (up to 20 MiB per transfer).
struct StoredEnvelope(postgres::Row);

impl AsRef<[u8]> for StoredEnvelope {
    fn as_ref(&self) -> &[u8] {
        self.0.get("envelope")
    }
}

impl Authority {
    pub(super) fn register(&self, r: &Registration) -> std::result::Result<Uuid, ServiceError> {
        let id = Uuid::new_v4();
        let mut pg = self.lock_conn()?;
        let mut tx = pg.client.transaction()?;
        tx.execute(
            "INSERT INTO credentials VALUES($1,$2,$3,$4,$5,$6,0)",
            &[
                &id.to_string(),
                &r.public_key.as_slice(),
                &r.actor_id,
                &r.actor_name,
                &r.installation_id.to_string(),
                &r.installation_name,
            ],
        )?;
        audit(&mut tx, "register", id, r)?;
        commit_write(tx);
        if let Ok(mut map) = self.credentials.write() {
            map.insert(id, r.clone());
        }
        Ok(id)
    }
    pub(super) fn revoke(&self, id: Uuid) -> std::result::Result<(), ServiceError> {
        let mut pg = self.lock_conn()?;
        let mut tx = pg.client.transaction()?;
        let row = tx
            .query_opt(
                "SELECT public_key,actor_id,actor_name,installation_id,installation_name,revoked FROM credentials WHERE credential_id=$1 FOR UPDATE",
                &[&id.to_string()],
            )?
            .ok_or(ServiceError::Unauthorized("unknown credential"))?;
        if row.get::<_, i64>(5) == 0 {
            let r = registration(&row)?;
            tx.execute(
                "UPDATE credentials SET revoked=1 WHERE credential_id=$1",
                &[&id.to_string()],
            )?;
            audit(&mut tx, "revoke", id, &r)?;
        }
        commit_write(tx);
        if let Ok(mut map) = self.credentials.write() {
            map.remove(&id);
        }
        Ok(())
    }
}
fn audit(tx: &mut Transaction<'_>, action: &str, id: Uuid, r: &Registration) -> Result<()> {
    let actor = whoami::account().ok();
    tx.execute("INSERT INTO admin_events SELECT COALESCE(max(event_id),0)+1,$1,$2,$3,$4,to_char(now() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"') FROM admin_events",
        &[&action,&id.to_string(),&actor,&serde_json::to_string(r)?])?;
    Ok(())
}

fn registration(row: &postgres::Row) -> Result<Registration> {
    Ok(Registration {
        public_key: row
            .get::<_, Vec<u8>>(0)
            .try_into()
            .map_err(|_| bad("invalid credential"))?,
        actor_id: row.get(1),
        actor_name: row.get(2),
        installation_id: Uuid::parse_str(row.get(3)).map_err(|_| bad("invalid installation"))?,
        installation_name: row.get(4),
    })
}
