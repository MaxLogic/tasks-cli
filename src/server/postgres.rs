//! PostgreSQL owns all persistent rows. A process-private, lazy, bounded SQLite
//! working copy supports the existing FTS5, export and task validation code. It
//! is never reopened. Cold/append-only tables (attachment envelopes, imports,
//! historical events, mutation receipts) stay in PostgreSQL so `/data` tmpfs
//! remains small and bounded. One PostgreSQL session owns the authority lease
//! and all commits. A lost session must never be replaced under an already
//! materialized working copy.
mod export;
mod reads;
mod schema;
mod search;
use super::{
    attachments::Download,
    maintenance,
    receipts::{ReceiptIdentity, ReceiptResponse},
    OwnedServer, Registration, ServiceError,
};
use crate::{
    attachment::frame,
    model::{
        render_keyed_task_id, AttachmentRecord, AttachmentSummary, Attribution, HistoryEvent,
        MetadataEvent, Pagination,
    },
    output::CommandPayload,
    remote::protocol::{TitleMatch, TitlesResult},
    store::{self, Store},
    viewer::ProjectStats,
    AppError,
};
use postgres::{
    binary_copy::BinaryCopyInWriter,
    fallible_iterator::FallibleIterator,
    types::{ToSql, Type},
    Client, NoTls, Statement, Transaction,
};
use rusqlite::{params, params_from_iter, types::Value, Connection};
pub use schema::{initialize, migrate};
use serde_json::{json, Value as JsonValue};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Condvar, Mutex, MutexGuard, RwLock,
    },
};
use uuid::Uuid;

type Result<T> = std::result::Result<T, AppError>;
type ViewerProjectSnapshot = (String, String, ProjectStats, Option<i64>);

struct ProjectionAttachmentRow {
    attachment_id: i64,
    task_id: i64,
    blob_id: i64,
    name: String,
    kind: String,
    media_type: String,
    added_event_id: i64,
    added_ms: i64,
    detached_event_id: Option<i64>,
    detached_ms: Option<i64>,
}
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

// Order is significant for foreign keys. These are the only SQL identifiers
// used in the transfer. The schema declares the same ordered columns.
const AUTH: &[&str] = &[
    "server_identity",
    "credentials",
    "replay_nonces",
    "admin_events",
];
const DATA: &[&str] = &[
    "project",
    "tasks",
    "dependencies",
    "task_labels",
    "events",
    "metadata_events",
    "imports",
    "mutation_receipts",
    "attachment_blobs",
    "task_attachments",
];
// Tables tracked on the disposable projection during mutations.
// `imports` is never mutated over HTTP; `mutation_receipts` is written directly
// to PostgreSQL in the commit transaction.
const TRACKED_DATA: &[&str] = &[
    "project",
    "tasks",
    "dependencies",
    "task_labels",
    "events",
    "metadata_events",
    "attachment_blobs",
    "task_attachments",
];
const HISTORY_FIELDS: [&str; 7] = [
    "title",
    "body",
    "status",
    "priority",
    "labels",
    "deps",
    "attachments",
];
const DEFAULT_PROJECTION_MAX_BYTES: u64 = 64 * 1024 * 1024;
const MIN_PROJECTION_MAX_BYTES: u64 = 4 * 1024 * 1024;

const CONSUME_NONCE_SQL: &str = "
WITH pruned AS (
  DELETE FROM replay_nonces
  WHERE expires < $4 AND NOT (credential_id = $1 AND nonce = $2)
),
cred AS (
  SELECT 1 AS ok FROM credentials WHERE credential_id = $1 AND revoked = 0 FOR SHARE
),
counts AS (
  SELECT
    count(*) FILTER (WHERE expires >= $4) AS total,
    count(*) FILTER (WHERE expires >= $4 AND credential_id = $1) AS per_cred
  FROM replay_nonces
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
    inserts: HashMap<&'static str, (Table, Statement)>,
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
            inserts: HashMap::new(),
            queries: HashMap::new(),
        })
    }

    pub(super) fn cached_query(&mut self, key: &'static str, sql: &str) -> Result<Statement> {
        if let Some(stmt) = self.queries.get(key) {
            return Ok(stmt.clone());
        }
        let stmt = self.client.prepare(sql)?;
        self.queries.insert(key, stmt.clone());
        Ok(stmt)
    }

    fn cached_insert(&mut self, name: &'static str) -> Result<(Table, Statement)> {
        if let Some(entry) = self.inserts.get(name) {
            return Ok(entry.clone());
        }
        let table = Table::describe_client(&mut self.client, name)?;
        let conflict = match name {
            "project" => "ON CONFLICT(project_id) DO UPDATE SET rules_markdown=excluded.rules_markdown,rules_version=excluded.rules_version,next_task_number=excluded.next_task_number,project_key=excluded.project_key",
            "tasks" => "ON CONFLICT(project_id,id) DO UPDATE SET title=excluded.title,body=excluded.body,status=excluded.status,version=excluded.version,updated_ms=excluded.updated_ms,priority=excluded.priority",
            "task_attachments" => "ON CONFLICT(project_id,attachment_id) DO UPDATE SET detached_event_id=excluded.detached_event_id,detached_ms=excluded.detached_ms WHERE task_attachments.detached_event_id IS NULL",
            _ => "",
        };
        let params = (1..=table.types.len())
            .map(|n| format!("${n}"))
            .collect::<Vec<_>>()
            .join(",");
        let stmt = self
            .client
            .prepare(&format!("INSERT INTO {name} VALUES({params}) {conflict}"))?;
        let pair = (table, stmt);
        self.inserts.insert(name, pair.clone());
        Ok(pair)
    }
}

/// Owned read/write lock backed by `std::sync::{Mutex, Condvar}` so guards
/// can move across blocking tasks (e.g., streaming exports) without requiring
/// a Tokio runtime.
struct OwnedSlotLock {
    // 0 = unlocked, >0 = active readers, -1 = exclusive writer
    state: Mutex<isize>,
    cv: Condvar,
}

impl OwnedSlotLock {
    fn new() -> Self {
        Self {
            state: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    fn read_owned(self: &Arc<Self>) -> OwnedReadGuard {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *state < 0 {
            state = self
                .cv
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *state += 1;
        OwnedReadGuard {
            lock: Arc::clone(self),
        }
    }

    fn acquire_for_materialize(
        self: &Arc<Self>,
        materialized: &AtomicBool,
    ) -> std::result::Result<OwnedWriteGuard, OwnedReadGuard> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if materialized.load(Ordering::Acquire) && *state >= 0 {
                *state += 1;
                return Err(OwnedReadGuard {
                    lock: Arc::clone(self),
                });
            }
            if *state == 0 {
                *state = -1;
                return Ok(OwnedWriteGuard {
                    lock: Arc::clone(self),
                    active: true,
                });
            }
            state = self
                .cv
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn try_write_owned(self: &Arc<Self>) -> Option<OwnedWriteGuard> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *state != 0 {
            return None;
        }
        *state = -1;
        Some(OwnedWriteGuard {
            lock: Arc::clone(self),
            active: true,
        })
    }
}

struct OwnedReadGuard {
    lock: Arc<OwnedSlotLock>,
}

impl Drop for OwnedReadGuard {
    fn drop(&mut self) {
        let mut state = self
            .lock
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *state -= 1;
        if *state == 0 {
            self.lock.cv.notify_all();
        }
    }
}

struct OwnedWriteGuard {
    lock: Arc<OwnedSlotLock>,
    active: bool,
}

impl OwnedWriteGuard {
    fn downgrade(mut self) -> OwnedReadGuard {
        let mut state = self
            .lock
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *state = 1;
        self.active = false;
        self.lock.cv.notify_all();
        OwnedReadGuard {
            lock: Arc::clone(&self.lock),
        }
    }
}

impl Drop for OwnedWriteGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut state = self
            .lock
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *state = 0;
        self.lock.cv.notify_all();
    }
}

/// Owned mutex backed by `std::sync::{Mutex, Condvar}` so writers on the same
/// project serialize cleanly without blocking concurrent readers or streaming
/// exports in SQLite WAL mode.
struct OwnedMutex {
    locked: Mutex<bool>,
    cv: Condvar,
}

impl OwnedMutex {
    fn new() -> Self {
        Self {
            locked: Mutex::new(false),
            cv: Condvar::new(),
        }
    }

    fn lock_owned(self: &Arc<Self>) -> OwnedMutexGuard {
        let mut locked = self
            .locked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *locked {
            locked = self
                .cv
                .wait(locked)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *locked = true;
        OwnedMutexGuard {
            lock: Arc::clone(self),
        }
    }
}

struct OwnedMutexGuard {
    lock: Arc<OwnedMutex>,
}

impl Drop for OwnedMutexGuard {
    fn drop(&mut self) {
        let mut locked = self
            .lock
            .locked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *locked = false;
        self.lock.cv.notify_one();
    }
}

struct ProjectSlot {
    // Shared by both readers (including streaming exports) and writers so
    // SQLite WAL allows writes while an export reads its snapshot. Taken
    // exclusively only during initial materialization and LRU eviction.
    lifecycle: Arc<OwnedSlotLock>,
    // Serializes mutations to the same project.
    write_lock: Arc<OwnedMutex>,
    materialized: AtomicBool,
    bytes: AtomicU64,
    last_used: AtomicU64,
}

impl ProjectSlot {
    fn new() -> Self {
        Self {
            lifecycle: Arc::new(OwnedSlotLock::new()),
            write_lock: Arc::new(OwnedMutex::new()),
            materialized: AtomicBool::new(false),
            bytes: AtomicU64::new(0),
            last_used: AtomicU64::new(0),
        }
    }
}

pub(crate) struct ProjectReadGuard {
    _guard: OwnedReadGuard,
}

pub(crate) struct ProjectWriteGuard {
    slot: Arc<ProjectSlot>,
    _life: OwnedReadGuard,
    _write: OwnedMutexGuard,
}

struct ProjectionCache {
    slots: Mutex<HashMap<Uuid, Arc<ProjectSlot>>>,
    clock: AtomicU64,
    max_bytes: u64,
}

impl ProjectionCache {
    fn new() -> Self {
        let max_bytes = std::env::var("TASKS_PROJECTION_MAX_MIB")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(|mib| {
                mib.saturating_mul(1024 * 1024)
                    .max(MIN_PROJECTION_MAX_BYTES)
            })
            .unwrap_or(DEFAULT_PROJECTION_MAX_BYTES);
        Self::with_max_bytes(max_bytes)
    }

    fn with_max_bytes(max_bytes: u64) -> Self {
        Self {
            slots: Mutex::new(HashMap::new()),
            clock: AtomicU64::new(1),
            max_bytes,
        }
    }

    fn slot(&self, project: Uuid) -> Result<Arc<ProjectSlot>> {
        let mut map = self
            .slots
            .lock()
            .map_err(|_| bad("projection cache lock poisoned"))?;
        let slot = Arc::clone(
            map.entry(project)
                .or_insert_with(|| Arc::new(ProjectSlot::new())),
        );
        slot.last_used.store(
            self.clock.fetch_add(1, Ordering::Relaxed),
            Ordering::Relaxed,
        );
        Ok(slot)
    }

    fn evict_if_needed(&self, dir: &Path, keep: Uuid) {
        self.evict_to_budget(dir, Some(keep), self.max_bytes);
    }

    fn evict_idle(&self, dir: &Path) {
        self.evict_to_budget(dir, None, 0);
    }

    fn evict_to_budget(&self, dir: &Path, keep: Option<Uuid>, budget: u64) {
        let entries: Vec<(Uuid, Arc<ProjectSlot>)> = {
            let Ok(map) = self.slots.lock() else {
                return;
            };
            map.iter()
                .map(|(&id, slot)| (id, Arc::clone(slot)))
                .collect()
        };
        let mut total: u64 = 0;
        let mut candidates: Vec<(u64, Uuid, Arc<ProjectSlot>)> = Vec::new();
        for (id, slot) in entries {
            if !slot.materialized.load(Ordering::Acquire) {
                continue;
            }
            let sz = slot.bytes.load(Ordering::Relaxed);
            total = total.saturating_add(sz);
            if Some(id) != keep {
                candidates.push((slot.last_used.load(Ordering::Relaxed), id, slot));
            }
        }
        if total <= budget {
            return;
        }
        candidates.sort_by_key(|(last_used, _, _)| *last_used);
        for (_, id, slot) in candidates {
            if total <= budget {
                break;
            }
            let Some(_guard) = slot.lifecycle.try_write_owned() else {
                continue;
            };
            if !slot.materialized.load(Ordering::Acquire) {
                continue;
            }
            let proj_dir = dir.join("projects").join(id.to_string());
            let _ = std::fs::remove_dir_all(&proj_dir);
            let freed = slot.bytes.swap(0, Ordering::Relaxed);
            slot.materialized.store(false, Ordering::Release);
            total = total.saturating_sub(freed);
        }
    }
}

pub struct Authority {
    export_config: zeroize::Zeroizing<String>,
    conn: Mutex<PgConn>,
    cache: tempfile::TempDir,
    snapshot_epoch: String,
    _lease: crate::storage::ExclusiveLock,
    credentials: RwLock<HashMap<Uuid, Registration>>,
    catalog: RwLock<HashSet<Uuid>>,
    project_keys: store::PgKeyMap,
    projections: ProjectionCache,
}

impl Authority {
    pub(super) fn lock_conn(&self) -> Result<MutexGuard<'_, PgConn>> {
        let guard = self
            .conn
            .lock()
            .map_err(|_| bad("authority connection unavailable"))?;
        if guard.client.is_closed() {
            // The session lease is gone. Let the supervisor reacquire it and
            // materialize fresh state rather than reconnecting to stale rows.
            eprintln!("PostgreSQL session closed; restart required");
            std::process::exit(5);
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

    pub(crate) fn project_keys(&self) -> store::PgKeyMap {
        Arc::clone(&self.project_keys)
    }

    pub(crate) fn evict_idle_projections(&self) {
        self.projections.evict_idle(self.cache.path());
    }

    fn sync_project_key(&self, project: Uuid, key: Option<String>, name: Option<String>) {
        if let Ok(mut map) = self.project_keys.write() {
            let mut old_name = None;
            map.retain(|_, (id, existing)| {
                if *id == project {
                    old_name = Some(existing.clone());
                    false
                } else {
                    true
                }
            });
            if let Some(key) = key {
                let label = name.or(old_name).unwrap_or_else(|| project.to_string());
                map.insert(key, (project, label));
            }
        }
    }

    /// Ensures a project's lean SQLite working copy is materialized and holds a
    /// lifecycle read lock so concurrent LRU eviction cannot remove it while in use.
    pub(crate) fn read_project(&self, project: Uuid) -> Result<ProjectReadGuard> {
        let slot = self.projections.slot(project)?;
        {
            let guard = slot.lifecycle.read_owned();
            if slot.materialized.load(Ordering::Acquire) {
                return Ok(ProjectReadGuard { _guard: guard });
            }
        }
        let excl = match slot.lifecycle.acquire_for_materialize(&slot.materialized) {
            Ok(excl) => excl,
            Err(guard) => return Ok(ProjectReadGuard { _guard: guard }),
        };
        let materialized_now = if !slot.materialized.load(Ordering::Acquire) {
            let bytes = self.materialize_project(project, false)?;
            slot.bytes.store(bytes, Ordering::Relaxed);
            slot.materialized.store(true, Ordering::Release);
            true
        } else {
            false
        };
        let guard = excl.downgrade();
        if materialized_now {
            self.projections.evict_if_needed(self.cache.path(), project);
        }
        Ok(ProjectReadGuard { _guard: guard })
    }

    /// Acquires the per-project writer mutex and a shared lifecycle read lock,
    /// materializing the lean SQLite working copy if needed. Holding a shared
    /// lifecycle lock lets writers commit in SQLite WAL mode while a streaming
    /// export retains its snapshot, while preventing LRU eviction mid-write.
    pub(crate) fn write_project(
        &self,
        project: Uuid,
        create_if_missing: bool,
    ) -> Result<ProjectWriteGuard> {
        let slot = self.projections.slot(project)?;
        let write = slot.write_lock.lock_owned();
        {
            let life = slot.lifecycle.read_owned();
            if slot.materialized.load(Ordering::Acquire) {
                return Ok(ProjectWriteGuard {
                    slot,
                    _life: life,
                    _write: write,
                });
            }
        }
        let excl = match slot.lifecycle.acquire_for_materialize(&slot.materialized) {
            Ok(excl) => excl,
            Err(life) => {
                return Ok(ProjectWriteGuard {
                    slot,
                    _life: life,
                    _write: write,
                })
            }
        };
        let materialized_now = if !slot.materialized.load(Ordering::Acquire) {
            let bytes = self.materialize_project(project, create_if_missing)?;
            slot.bytes.store(bytes, Ordering::Relaxed);
            slot.materialized.store(true, Ordering::Release);
            true
        } else {
            false
        };
        let life = excl.downgrade();
        if materialized_now {
            self.projections.evict_if_needed(self.cache.path(), project);
        }
        Ok(ProjectWriteGuard {
            slot,
            _life: life,
            _write: write,
        })
    }

    pub(crate) fn refresh_project_size(&self, project: Uuid, guard: &ProjectWriteGuard) {
        let size = project_dir_bytes(self.cache.path(), project);
        guard.slot.bytes.store(size, Ordering::Relaxed);
        self.projections.evict_if_needed(self.cache.path(), project);
    }

    fn materialize_project(&self, project: Uuid, create_if_missing: bool) -> Result<u64> {
        let id = project.to_string();
        let dir = self.cache.path();
        let proj_dir = dir.join("projects").join(&id);
        let _ = std::fs::remove_dir_all(&proj_dir);

        // Fetch only the active working rows from PostgreSQL under one short
        // read-only transaction. Cold blobs, imports, receipts and historical
        // event snapshots stay in PostgreSQL.
        let snapshot = {
            let mut pg = self.lock_conn()?;
            let mut tx = pg.client.build_transaction().read_only(true).start()?;
            let project_row = tx.query_opt(
                "SELECT rules_markdown, rules_version, next_task_number, project_key
                 FROM project WHERE project_id = $1",
                &[&id],
            )?;
            let Some(project_row) = project_row else {
                tx.commit()?;
                if create_if_missing {
                    let conn = store::prepare_pg_projection(dir, &project, true)?;
                    drop(conn);
                    return Ok(project_dir_bytes(dir, project));
                }
                return Err(AppError::NotFound("unknown server project".into()));
            };
            let rules_bytes: Vec<u8> = project_row.get(0);
            let rules_markdown = String::from_utf8(rules_bytes)
                .map_err(|_| bad("stored rules markdown is not UTF-8"))?;
            let rules_version: i64 = project_row.get(1);
            let next_task_number: i64 = project_row.get(2);
            let project_key: Option<String> = project_row.get(3);

            let task_rows = tx.query(
                "SELECT id, title, body, status, version, created_ms, updated_ms, priority
                 FROM tasks WHERE project_id = $1 ORDER BY id",
                &[&id],
            )?;
            let mut tasks = Vec::with_capacity(task_rows.len());
            for row in task_rows {
                let body_bytes: Vec<u8> = row.get(2);
                let body = String::from_utf8(body_bytes)
                    .map_err(|_| bad("stored task markdown is not UTF-8"))?;
                tasks.push((
                    row.get::<_, i64>(0),
                    row.get::<_, String>(1),
                    body,
                    row.get::<_, String>(3),
                    row.get::<_, i64>(4),
                    row.get::<_, i64>(5),
                    row.get::<_, i64>(6),
                    row.get::<_, String>(7),
                ));
            }

            let deps: Vec<(i64, i64)> = tx
                .query(
                    "SELECT task_id, depends_on_id FROM dependencies WHERE project_id = $1",
                    &[&id],
                )?
                .into_iter()
                .map(|r| (r.get(0), r.get(1)))
                .collect();

            let labels: Vec<(i64, String)> = tx
                .query(
                    "SELECT task_id, label FROM task_labels WHERE project_id = $1",
                    &[&id],
                )?
                .into_iter()
                .map(|r| (r.get(0), r.get(1)))
                .collect();

            // Metadata only: attachment_blobs.envelope stays in PostgreSQL.
            let blobs: Vec<(i64, String, i64, String, i64, i64)> = tx
                .query(
                    "SELECT blob_id, content_sha256, original_size, codec, stored_size, created_ms
                     FROM attachment_blobs WHERE project_id = $1 ORDER BY blob_id",
                    &[&id],
                )?
                .into_iter()
                .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5)))
                .collect();

            let attachments: Vec<ProjectionAttachmentRow> = tx
                .query(
                    "SELECT attachment_id, task_id, blob_id, name, kind, media_type,
                            added_event_id, added_ms, detached_event_id, detached_ms
                     FROM task_attachments WHERE project_id = $1 ORDER BY attachment_id",
                    &[&id],
                )?
                .into_iter()
                .map(|r| ProjectionAttachmentRow {
                    attachment_id: r.get(0),
                    task_id: r.get(1),
                    blob_id: r.get(2),
                    name: r.get(3),
                    kind: r.get(4),
                    media_type: r.get(5),
                    added_event_id: r.get(6),
                    added_ms: r.get(7),
                    detached_event_id: r.get(8),
                    detached_ms: r.get(9),
                })
                .collect();

            let max_event_id: i64 = tx
                .query_one(
                    "SELECT COALESCE(MAX(event_id), 0) FROM events WHERE project_id = $1",
                    &[&id],
                )?
                .get(0);

            let max_meta_id: i64 = tx
                .query_one(
                    "SELECT COALESCE(MAX(event_id), 0) FROM metadata_events WHERE project_id = $1",
                    &[&id],
                )?
                .get(0);

            let latest_archive: Option<(i64, String, i64, String, String)> = tx
                .query_opt(
                    "SELECT event_id, operation, created_ms, snapshot_json, attribution_json
                     FROM metadata_events WHERE project_id = $1 AND operation = 'viewer-archive'
                     ORDER BY event_id DESC LIMIT 1",
                    &[&id],
                )?
                .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)));

            let latest_create: Option<(i64, String, i64, String, String)> = tx
                .query_opt(
                    "SELECT event_id, operation, created_ms, snapshot_json, attribution_json
                     FROM metadata_events WHERE project_id = $1 AND operation = 'create'
                     ORDER BY event_id DESC LIMIT 1",
                    &[&id],
                )?
                .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)));

            tx.commit()?;
            (
                rules_markdown,
                rules_version,
                next_task_number,
                project_key,
                tasks,
                deps,
                labels,
                blobs,
                attachments,
                max_event_id,
                max_meta_id,
                latest_archive,
                latest_create,
            )
        };

        let (
            rules_markdown,
            rules_version,
            next_task_number,
            project_key,
            tasks,
            deps,
            labels,
            blobs,
            attachments,
            max_event_id,
            max_meta_id,
            latest_archive,
            latest_create,
        ) = snapshot;

        // Build the lean SQLite file without FTS triggers first, then rebuild
        // FTS5 in one bulk pass before enabling triggers.
        let mut conn = store::prepare_pg_projection(dir, &project, false)?;
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE project SET rules_markdown=?1, rules_version=?2, next_task_number=?3, project_key=?4 WHERE project_id=?5",
            params![rules_markdown, rules_version, next_task_number, project_key, id],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO tasks(id,title,body,status,version,created_ms,updated_ms,priority)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            )?;
            for (tid, title, body, status, version, created_ms, updated_ms, priority) in tasks {
                stmt.execute(params![
                    tid, title, body, status, version, created_ms, updated_ms, priority
                ])?;
            }
        }
        {
            let mut stmt =
                tx.prepare("INSERT INTO dependencies(task_id,depends_on_id) VALUES(?1,?2)")?;
            for (task_id, depends_on_id) in deps {
                stmt.execute(params![task_id, depends_on_id])?;
            }
        }
        {
            let mut stmt = tx.prepare("INSERT INTO task_labels(task_id,label) VALUES(?1,?2)")?;
            for (task_id, label) in labels {
                stmt.execute(params![task_id, label])?;
            }
        }
        {
            let mut stmt = tx.prepare(
                "INSERT INTO attachment_blobs(blob_id,content_sha256,original_size,codec,stored_size,created_ms,envelope)
                 VALUES(?1,?2,?3,?4,?5,?6,x'')",
            )?;
            for (blob_id, sha, orig, codec, stored, created_ms) in blobs {
                stmt.execute(params![blob_id, sha, orig, codec, stored, created_ms])?;
            }
        }
        {
            let mut stmt = tx.prepare(
                "INSERT INTO task_attachments(attachment_id,task_id,blob_id,name,kind,media_type,added_event_id,added_ms,detached_event_id,detached_ms)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            )?;
            for a in attachments {
                stmt.execute(params![
                    a.attachment_id,
                    a.task_id,
                    a.blob_id,
                    a.name,
                    a.kind,
                    a.media_type,
                    a.added_event_id,
                    a.added_ms,
                    a.detached_event_id,
                    a.detached_ms
                ])?;
            }
        }
        if max_event_id > 0 {
            tx.execute(
                "INSERT INTO events(event_id,task_id,entity_type,operation,resulting_version,created_ms,snapshot_json,attribution_json)
                 VALUES(?1,NULL,'watermark','watermark',0,0,'{}',NULL)",
                [max_event_id],
            )?;
            tx.execute(
                "INSERT INTO sqlite_sequence(name,seq) VALUES('events',?1)
                 ON CONFLICT DO NOTHING",
                [max_event_id],
            )
            .ok();
            tx.execute(
                "UPDATE sqlite_sequence SET seq=?1 WHERE name='events' AND seq<?1",
                [max_event_id],
            )?;
        }
        for row in [latest_create, latest_archive].into_iter().flatten() {
            tx.execute(
                "INSERT OR IGNORE INTO metadata_events(event_id,operation,created_ms,snapshot_json,attribution_json)
                 VALUES(?1,?2,?3,?4,?5)",
                params![row.0, row.1, row.2, row.3, row.4],
            )?;
        }
        if max_meta_id > 0 {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_sequence WHERE name='metadata_events')",
                [],
                |r| r.get(0),
            )?;
            if exists {
                tx.execute(
                    "UPDATE sqlite_sequence SET seq=?1 WHERE name='metadata_events' AND seq<?1",
                    [max_meta_id],
                )?;
            } else {
                tx.execute(
                    "INSERT INTO sqlite_sequence(name,seq) VALUES('metadata_events',?1)",
                    [max_meta_id],
                )?;
            }
        }
        tx.execute_batch("INSERT INTO tasks_fts(tasks_fts) VALUES('rebuild');")?;
        crate::full_text::create_triggers(&tx)?;
        tx.commit()?;
        drop(conn);
        Ok(project_dir_bytes(dir, project))
    }
}

fn project_dir_bytes(root: &Path, project: Uuid) -> u64 {
    let dir = root.join("projects").join(project.to_string());
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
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

#[derive(Clone)]
struct Table {
    name: &'static str,
    scoped: bool,
    cols: String,
    types: Vec<Type>,
    order: String,
}
impl Table {
    fn from_statement(name: &'static str, s: &Statement) -> Result<Self> {
        let scoped = DATA.contains(&name) && name != "project";
        let fields = &s.columns()[usize::from(scoped)..];
        if fields.iter().any(|c| {
            !c.name()
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        }) {
            return Err(bad("unexpected column in ledger schema"));
        }
        let cols = fields
            .iter()
            .map(|c| c.name())
            .collect::<Vec<_>>()
            .join(",");
        let types = s.columns().iter().map(|c| c.type_().clone()).collect();
        let collated;
        let order = match name {
            "dependencies" => "task_id,depends_on_id",
            "task_labels" => "task_id,label COLLATE \"C\"",
            "replay_nonces" => "credential_id COLLATE \"C\",nonce COLLATE \"C\"",
            _ if fields[0].type_() == &Type::TEXT => {
                collated = format!("{} COLLATE \"C\"", fields[0].name());
                &collated
            }
            _ => fields[0].name(),
        }
        .to_owned();
        Ok(Self {
            name,
            scoped,
            cols,
            types,
            order,
        })
    }
    fn describe(tx: &mut Transaction<'_>, name: &'static str) -> Result<Self> {
        let s = tx.prepare(&format!("SELECT * FROM {name} LIMIT 0"))?;
        Self::from_statement(name, &s)
    }
    fn describe_client(client: &mut Client, name: &'static str) -> Result<Self> {
        let s = client.prepare(&format!("SELECT * FROM {name} LIMIT 0"))?;
        Self::from_statement(name, &s)
    }
    fn source(
        &self,
        sqlite: &Connection,
        id: &str,
        filter: &str,
        compute_hash: bool,
        envelopes: Option<&HashMap<String, &[u8]>>,
        mut emit: impl FnMut(&[&(dyn ToSql + Sync)]) -> Result<()>,
    ) -> Result<(u64, [u8; 32])> {
        let mut statement = sqlite.prepare(&format!(
            "SELECT {} FROM {} {} ORDER BY {}",
            self.cols,
            self.name,
            filter,
            self.order.replace(" COLLATE \"C\"", "")
        ))?;
        let mut rows = statement.query([])?;
        let mut digest = Sha256::new();
        let mut count = 0;
        let is_blobs = self.name == "attachment_blobs";
        while let Some(row) = rows.next()? {
            let mut values: Vec<Box<dyn ToSql + Sync>> = Vec::with_capacity(self.types.len());
            if self.scoped {
                values.push(Box::new(id));
            }
            let mut blob_sha: Option<String> = None;
            for (i, t) in self.types.iter().skip(usize::from(self.scoped)).enumerate() {
                let v = row.get::<_, Value>(i)?;
                if compute_hash {
                    hash(&mut digest, &v)?;
                }
                if is_blobs && i == 1 {
                    if let Value::Text(ref s) = v {
                        blob_sha = Some(s.clone());
                    }
                }
                values.push(match (t, &v) {
                    (&Type::INT8, Value::Integer(n)) => Box::new(*n),
                    (&Type::TEXT, Value::Text(s)) => Box::new(s.clone()),
                    (&Type::BYTEA, Value::Text(s)) if matches!(self.name, "tasks" | "project") => {
                        Box::new(s.as_bytes().to_vec())
                    }
                    (&Type::BYTEA, Value::Blob(b)) if is_blobs && b.is_empty() => {
                        let real = blob_sha
                            .as_deref()
                            .and_then(|sha| envelopes.and_then(|map| map.get(sha).copied()))
                            .ok_or_else(|| bad("missing attachment envelope during PG commit"))?;
                        Box::new(real.to_vec())
                    }
                    (&Type::BYTEA, Value::Blob(b)) => Box::new(b.clone()),
                    (&Type::INT8, Value::Null) => Box::new(None::<i64>),
                    (&Type::TEXT, Value::Null) => Box::new(None::<String>),
                    _ => return Err(bad("unexpected value during ledger transfer")),
                });
            }
            emit(&values.iter().map(|b| b.as_ref()).collect::<Vec<_>>())?;
            count += 1;
        }
        Ok((
            count,
            if compute_hash {
                digest.finalize().into()
            } else {
                [0u8; 32]
            },
        ))
    }
    fn read(
        &self,
        tx: &mut Transaction<'_>,
        id: Option<&str>,
        sqlite: Option<&Connection>,
        compute_hash: bool,
    ) -> Result<(u64, [u8; 32])> {
        let scoped = id.is_some();
        let filter = if scoped { "WHERE project_id=$1" } else { "" };
        let sql = format!(
            "SELECT {} FROM {} {} ORDER BY {}",
            self.cols, self.name, filter, self.order
        );
        let mut rows = tx.query_raw(&sql, id)?;
        let mut insert = sqlite
            .map(|s| {
                s.prepare(&format!(
                    "INSERT INTO {}({}) VALUES({})",
                    self.name,
                    self.cols,
                    vec!["?"; self.types.len() - usize::from(self.scoped)].join(",")
                ))
            })
            .transpose()?;
        let mut digest = Sha256::new();
        let mut count = 0;
        while let Some(row) = rows.next()? {
            let mut values = Vec::with_capacity(self.types.len());
            for (i, t) in self.types.iter().skip(usize::from(self.scoped)).enumerate() {
                let v = match *t {
                    Type::INT8 => row.try_get::<_, Option<i64>>(i)?.map(Value::Integer),
                    Type::TEXT => row.try_get::<_, Option<String>>(i)?.map(Value::Text),
                    Type::BYTEA if matches!(self.name, "tasks" | "project") => Some(Value::Text(
                        String::from_utf8(row.try_get(i)?)
                            .map_err(|_| bad("stored markdown is not UTF-8"))?,
                    )),
                    Type::BYTEA => row.try_get::<_, Option<Vec<u8>>>(i)?.map(Value::Blob),
                    _ => return Err(bad("unsupported PostgreSQL column type")),
                }
                .unwrap_or(Value::Null);
                if compute_hash {
                    hash(&mut digest, &v)?;
                }
                values.push(v);
            }
            if let Some(s) = insert.as_mut() {
                s.execute(params_from_iter(values))?;
            }
            count += 1;
        }
        Ok((
            count,
            if compute_hash {
                digest.finalize().into()
            } else {
                [0u8; 32]
            },
        ))
    }
    fn import(
        &self,
        tx: &mut Transaction<'_>,
        source: &Connection,
        scope: Option<&str>,
    ) -> Result<u64> {
        let mut copy = BinaryCopyInWriter::new(
            tx.copy_in(&format!("COPY {} FROM STDIN BINARY", self.name))?,
            &self.types,
        );
        let proof = self.source(source, scope.unwrap_or_default(), "", true, None, |args| {
            Ok(copy.write(args)?)
        })?;
        let count = copy.finish()?;
        if proof.0 != count || self.read(tx, scope, None, true)? != proof {
            return Err(bad(&format!(
                "row count or SHA-256 mismatch in {}",
                self.name
            )));
        }
        Ok(count)
    }
}
fn hash(h: &mut Sha256, v: &Value) -> Result<()> {
    let bytes = match v {
        Value::Null => {
            h.update([0]);
            return Ok(());
        }
        Value::Integer(n) => {
            h.update([1]);
            h.update(n.to_be_bytes());
            return Ok(());
        }
        Value::Text(s) => {
            h.update([2]);
            s.as_bytes()
        }
        Value::Blob(b) => {
            h.update([3]);
            b.as_slice()
        }
        _ => return Err(bad("unexpected numeric type")),
    };
    h.update((bytes.len() as u64).to_be_bytes());
    h.update(bytes);
    Ok(())
}
fn tables(tx: &mut Transaction<'_>, names: &[&'static str]) -> Result<Vec<Table>> {
    names
        .iter()
        .map(|&name| Table::describe(tx, name))
        .collect()
}

pub fn import(root: &Path, file: &Path) -> std::result::Result<serde_json::Value, ServiceError> {
    let source = OwnedServer::open(root)?;
    let mut db = connect(file)?;
    let mut tx = db.transaction().map_err(AppError::from)?;
    tx.batch_execute(include_str!("postgres.sql"))
        .map_err(AppError::from)?;
    let auth = source.connect()?;
    maintenance::check_db(&auth)?;
    for t in tables(&mut tx, AUTH)? {
        t.import(&mut tx, &auth, None)?;
    }
    let data = tables(&mut tx, DATA)?;
    let mut counts = vec![0u64; data.len()];
    for uuid in maintenance::project_ids(root)? {
        let id = uuid.to_string();
        let s = Store::open_readonly(root, &id)?;
        maintenance::check_db(&s.conn)?;
        for (i, t) in data.iter().enumerate() {
            counts[i] += t.import(&mut tx, &s.conn, Some(&id))?;
        }
    }
    let published = Table::describe(&mut tx, "projects")?.import(&mut tx, &auth, None)?;
    schema::upgrade(&mut tx)?;
    tx.commit().map_err(AppError::from)?;
    let mut report =
        serde_json::json!({"published":published,"server_id":source.server_id(),"verified":true});
    for (t, n) in data.iter().zip(counts) {
        report[t.name] = n.into();
    }
    Ok(report)
}

// Only remove recognizable working copies owned by this exact authority.
// The local lease also protects a process still draining after a lost PG session.
fn fresh_cache(
    root: &Path,
    db: &mut Client,
) -> Result<(tempfile::TempDir, crate::storage::ExclusiveLock)> {
    std::fs::create_dir_all(root)?;
    let server_id: String = db
        .query_one(
            "SELECT server_id FROM server_identity WHERE singleton=1",
            &[],
        )?
        .get(0);
    let id = Uuid::parse_str(&server_id).map_err(|_| bad("invalid authority UUID"))?;
    let lease = crate::storage::acquire_exclusive_lock_for(
        &root.join(".tasks-projection.lock"),
        std::time::Duration::ZERO,
    )?;
    let prefix = format!("projection-{id}-");
    for item in std::fs::read_dir(root)? {
        let item = item?;
        let name = item.file_name();
        let Some(name) = name.to_str().filter(|n| n.starts_with(&prefix)) else {
            continue;
        };
        if !item.file_type()?.is_dir() {
            continue;
        }
        let marker = item.path().join(".tasks-owned-projection");
        if marker
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() == name.len() as u64)
            && std::fs::read_to_string(marker)? == name
        {
            std::fs::remove_dir_all(item.path())?;
        }
    }
    let dir = tempfile::Builder::new().prefix(&prefix).tempdir_in(root)?;
    let name = dir
        .path()
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| bad("invalid working directory name"))?;
    std::fs::write(dir.path().join(".tasks-owned-projection"), name)?;
    Ok((dir, lease))
}

pub fn open(root: &Path, file: &Path) -> std::result::Result<OwnedServer, ServiceError> {
    let export_config = zeroize::Zeroizing::new(std::fs::read_to_string(file)?);
    let mut db = leased_session(&export_config)?;
    schema::check(&mut db)?;
    let (cache, lease) = fresh_cache(root, &mut db)?;
    let dir = cache.path();
    let mut auth = Connection::open(dir.join("server.sqlite"))?;
    auth.execute_batch("PRAGMA synchronous=OFF; PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
    auth.execute_batch(include_str!("schema.sql"))?;
    auth.execute_batch(include_str!("catalog_schema.sql"))?;
    auth.pragma_update(None, "user_version", 2)?;

    let mut catalog = HashSet::new();
    let mut credentials = HashMap::new();
    let mut project_keys = HashMap::new();
    {
        let mut tx = db.build_transaction().read_only(true).start()?;
        let a = auth.transaction()?;
        for name in ["server_identity", "projects"] {
            Table::describe(&mut tx, name)?.read(&mut tx, None, Some(&a), false)?;
        }
        a.commit()?;
        for row in tx.query("SELECT project_id FROM projects", &[])? {
            let id_str: &str = row.get(0);
            if let Ok(uuid) = Uuid::parse_str(id_str) {
                catalog.insert(uuid);
            }
        }
        for row in tx.query(
            "SELECT p.project_id, COALESCE(c.name, p.project_id), p.project_key
             FROM project p LEFT JOIN projects c USING(project_id)
             WHERE p.project_key IS NOT NULL",
            &[],
        )? {
            let id_str: &str = row.get(0);
            let name: String = row.get(1);
            let key: String = row.get(2);
            if let Ok(uuid) = Uuid::parse_str(id_str) {
                project_keys.insert(key, (uuid, name));
            }
        }
        for row in tx.query(
            "SELECT credential_id,public_key,actor_id,actor_name,installation_id,installation_name
             FROM credentials WHERE revoked=0",
            &[],
        )? {
            let cid = Uuid::parse_str(row.get(0)).map_err(|_| bad("invalid credential UUID"))?;
            let reg = Registration {
                public_key: row
                    .get::<_, Vec<u8>>(1)
                    .try_into()
                    .map_err(|_| bad("invalid credential"))?,
                actor_id: row.get(2),
                actor_name: row.get(3),
                installation_id: Uuid::parse_str(row.get(4))
                    .map_err(|_| bad("invalid installation"))?,
                installation_name: row.get(5),
            };
            credentials.insert(cid, reg);
        }
        tx.commit().map_err(AppError::from)?;
    }
    drop(auth);

    let snapshot_epoch = format!(
        "pg-projection:{}",
        cache
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| bad("invalid working directory name"))?
    );
    let pg_conn = PgConn::new(db)?;
    let mut server = OwnedServer::open(dir)?;
    server.pg = Some(Authority {
        export_config,
        conn: Mutex::new(pg_conn),
        cache,
        snapshot_epoch,
        _lease: lease,
        credentials: RwLock::new(credentials),
        catalog: RwLock::new(catalog),
        project_keys: Arc::new(RwLock::new(project_keys)),
        projections: ProjectionCache::new(),
    });
    Ok(server)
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
            .query_opt(&stmt, &[&id.to_string()])?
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
            .query_one(&stmt, &[&id_str, &nonce, &expires, &cutoff])?;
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
        let row = pg.client.query_opt(
            &stmt,
            &[&project.to_string(), &identity.request_id.to_string()],
        )?;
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

    pub(super) fn unique_key(&self, project: Uuid, key: &str) -> Result<()> {
        let mut pg = self.lock_conn()?;
        let stmt = pg.cached_query(
            "unique_key",
            "SELECT project_id FROM project WHERE project_key = $1",
        )?;
        if let Some(row) = pg.client.query_opt(&stmt, &[&key])? {
            let owner: &str = row.get(0);
            if owner != project.to_string() {
                return Err(AppError::Conflict(format!(
                    "project key {key} is already used by {owner}"
                )));
            }
        }
        Ok(())
    }

    pub(super) fn projects_page(&self, after: &str, limit: usize) -> Result<JsonValue> {
        let mut pg = self.lock_conn()?;
        let stmt = pg.cached_query(
            "projects_page",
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
        )?;
        let fetch = (limit + 1) as i64;
        let mut rows = pg.client.query(&stmt, &[&after, &fetch])?;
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
        let mut pg = self.lock_conn()?;
        let stmt = pg.cached_query(
            "viewer_projects_snapshots",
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
        )?;
        let rows = pg.client.query(&stmt, &[])?;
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
        let own_id = own_project.to_string();
        let mut pg = self.lock_conn()?;
        let own_key_stmt = pg.cached_query(
            "project_key_by_id",
            "SELECT project_key FROM project WHERE project_id = $1",
        )?;
        let own_key: Option<String> = pg
            .client
            .query_opt(&own_key_stmt, &[&own_id])?
            .and_then(|r| r.get(0));

        let mut by_slot = BTreeMap::<Option<String>, Vec<i64>>::new();
        for reference in references {
            let reference =
                crate::model::parse_task_ref(&reference).map_err(AppError::validation)?;
            if reference.id == 0 || reference.id > i64::MAX as u64 {
                return Err(AppError::validation("invalid title lookup ID"));
            }
            let key = reference
                .key
                .filter(|k| Some(k.as_str()) != own_key.as_deref());
            by_slot.entry(key).or_default().push(reference.id as i64);
        }

        const BUDGET: u64 = 4 * 1024 * 1024;
        let mut used: u64 = 0;
        let mut titles = HashMap::<(Option<String>, u64), String>::new();
        let mut known_keys = Vec::new();

        if let Some(ids) = by_slot.get(&None) {
            let stmt = pg.cached_query(
                "titles_own",
                "SELECT id, title FROM tasks WHERE project_id = $1 AND id = ANY($2)",
            )?;
            for row in pg.client.query(&stmt, &[&own_id, ids])? {
                let id = row.get::<_, i64>(0) as u64;
                let title: String = row.get(1);
                used = used.saturating_add(title.len() as u64);
                if used > BUDGET {
                    return Err(AppError::ResponseLimit(
                        "title lookup exceeds the response budget; request fewer references".into(),
                    ));
                }
                titles.insert((None, id), title);
            }
        }

        let foreign_keys: Vec<String> = by_slot.keys().filter_map(|k| k.clone()).collect();
        if !foreign_keys.is_empty() {
            let resolve_stmt = pg.cached_query(
                "foreign_projects_by_key",
                "SELECT p.project_key, p.project_id
                 FROM project p JOIN projects c USING (project_id)
                 WHERE p.project_key = ANY($1)
                 ORDER BY p.project_key",
            )?;
            let resolved: Vec<(String, String)> = pg
                .client
                .query(&resolve_stmt, &[&foreign_keys])?
                .into_iter()
                .map(|r| (r.get(0), r.get(1)))
                .collect();
            let title_stmt = pg.cached_query(
                "titles_own",
                "SELECT id, title FROM tasks WHERE project_id = $1 AND id = ANY($2)",
            )?;
            for (key, pid) in resolved {
                let key_opt = Some(key.clone());
                let Some(ids) = by_slot.get(&key_opt) else {
                    continue;
                };
                for row in pg.client.query(&title_stmt, &[&pid, ids])? {
                    let id = row.get::<_, i64>(0) as u64;
                    let title: String = row.get(1);
                    used = used.saturating_add(title.len() as u64);
                    if used > BUDGET {
                        return Err(AppError::ResponseLimit(
                            "title lookup exceeds the response budget; request fewer references"
                                .into(),
                        ));
                    }
                    titles.insert((key_opt.clone(), id), title);
                }
                known_keys.push(key);
            }
        }

        let mut titles = titles
            .into_iter()
            .map(|((key, id), title)| TitleMatch { key, id, title })
            .collect::<Vec<_>>();
        titles.sort_by(|a, b| (&a.key, a.id).cmp(&(&b.key, b.id)));
        Ok(TitlesResult { titles, known_keys })
    }

    fn resolve_ref_pg(
        pg: &mut PgConn,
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
        let stmt = pg.cached_query(
            "foreign_owner_by_key",
            "SELECT p.project_id, c.name FROM project p JOIN projects c USING(project_id) WHERE p.project_key = $1",
        )?;
        let owner = pg.client.query_opt(&stmt, &[&foreign_key])?;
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

    pub(super) fn history(
        &self,
        project: Uuid,
        raw_id: &str,
        after: Option<u64>,
        limit: usize,
        event: Option<u64>,
    ) -> Result<(Option<String>, CommandPayload)> {
        let pid = project.to_string();
        let mut pg = self.lock_conn()?;
        let key_stmt = pg.cached_query(
            "project_key_by_id",
            "SELECT project_key FROM project WHERE project_id = $1",
        )?;
        let project_key: Option<String> = pg
            .client
            .query_opt(&key_stmt, &[&pid])?
            .and_then(|r| r.get(0));
        let task_id = Self::resolve_ref_pg(&mut pg, project, project_key.as_deref(), raw_id)?;
        let display_id = render_keyed_task_id(project_key.as_deref(), task_id);

        if let Some(event_id) = event {
            let stmt = pg.cached_query(
                "history_event",
                "SELECT e.event_id, e.task_id, e.entity_type, e.operation, e.resulting_version,
                        e.created_ms, e.snapshot_json, e.attribution_json,
                        (SELECT p.snapshot_json FROM events p
                         WHERE p.project_id = e.project_id AND p.task_id = e.task_id
                           AND p.entity_type = 'task' AND p.event_id < e.event_id
                         ORDER BY p.event_id DESC LIMIT 1) AS ps
                 FROM events e
                 WHERE e.project_id = $1 AND e.event_id = $2 AND e.task_id = $3 AND e.entity_type = 'task'
                 LIMIT 1",
            )?;
            let ev_i64 = i64::try_from(event_id)
                .map_err(|_| AppError::Validation("event ID exceeds supported range".into()))?;
            let row = pg
                .client
                .query_opt(&stmt, &[&pid, &ev_i64, &(task_id as i64)])?
                .ok_or_else(|| {
                    AppError::NotFound(format!(
                        "event {event_id} not found for task {display_id} in project {project}; run tasks history --project {project} to list events"
                    ))
                })?;
            let mut item = pg_history_event(&row, true)?;
            if item.snapshot_json.is_none() {
                item.snapshot_json = Some(row.get::<_, String>(6));
            }
            return Ok((
                project_key,
                CommandPayload::History {
                    id: task_id,
                    display_id,
                    items: vec![item],
                    has_more: false,
                    next_after: None,
                },
            ));
        }

        if !(1..=100).contains(&limit) {
            return Err(AppError::Validation(format!(
                "invalid limit {limit}: the list limit must be between 1 and 100; pass --limit with a value in that range"
            )));
        }
        let after_i64 = i64::try_from(after.unwrap_or(0))
            .map_err(|_| AppError::Validation("history cursor exceeds supported range".into()))?;
        let fetch = (limit + 1) as i64;
        let stmt = pg.cached_query(
            "history_page_v2",
            "SELECT event_id, task_id, entity_type, operation, resulting_version,
                    created_ms, snapshot_json, attribution_json
             FROM events
             WHERE project_id = $1 AND task_id = $2 AND event_id > $3
             ORDER BY event_id ASC LIMIT $4",
        )?;
        let rows = pg
            .client
            .query(&stmt, &[&pid, &(task_id as i64), &after_i64, &fetch])?;
        let has_more = rows.len() > limit;
        let page_len = rows.len().min(limit);
        let mut prev_snapshot: Option<String> = if let Some(first) = rows.first() {
            let first_id: i64 = first.get(0);
            let prev_stmt = pg.cached_query(
                "history_prev_snapshot",
                "SELECT snapshot_json FROM events
                 WHERE project_id = $1 AND task_id = $2 AND entity_type = 'task' AND event_id < $3
                 ORDER BY event_id DESC LIMIT 1",
            )?;
            pg.client
                .query_opt(&prev_stmt, &[&pid, &(task_id as i64), &first_id])?
                .map(|r| r.get(0))
        } else {
            None
        };
        let mut items = Vec::with_capacity(page_len);
        for row in rows.iter().take(page_len) {
            let snapshot_text: &str = row.get(6);
            let entity_type: String = row.get(2);
            let attribution_text: Option<&str> = row.get(7);
            let attribution = attribution_text.map(serde_json::from_str).transpose()?;
            let changed_fields = compute_changed_fields(snapshot_text, prev_snapshot.as_deref());
            if entity_type == "task" {
                prev_snapshot = Some(snapshot_text.to_owned());
            }
            items.push(HistoryEvent {
                event_id: row.get::<_, i64>(0) as u64,
                task_id: row.get::<_, Option<i64>>(1).map(|v| v as u64),
                entity_type,
                operation: row.get(3),
                resulting_version: row.get(4),
                created_ms: row.get(5),
                attribution,
                changed_fields,
                snapshot_json: None,
            });
        }
        let next_after = items.last().map(|r| r.event_id);
        Ok((
            project_key,
            CommandPayload::History {
                id: task_id,
                display_id,
                items,
                has_more,
                next_after,
            },
        ))
    }

    pub(super) fn project_history(
        &self,
        project: Uuid,
        after: Option<u64>,
        limit: usize,
    ) -> Result<(Option<String>, CommandPayload)> {
        if !(1..=100).contains(&limit) {
            return Err(AppError::Validation(format!(
                "invalid limit {limit}: the list limit must be between 1 and 100; pass --limit with a value in that range"
            )));
        }
        let after_i64 = i64::try_from(after.unwrap_or(0)).map_err(|_| {
            AppError::Validation("metadata cursor exceeds the supported event range".into())
        })?;
        let pid = project.to_string();
        let mut pg = self.lock_conn()?;
        let key_stmt = pg.cached_query(
            "project_key_by_id",
            "SELECT project_key FROM project WHERE project_id = $1",
        )?;
        let project_key: Option<String> = pg
            .client
            .query_opt(&key_stmt, &[&pid])?
            .and_then(|r| r.get(0));

        let budget_stmt = pg.cached_query(
            "project_history_budget",
            "SELECT COALESCE(SUM(octet_length(snapshot_json)::bigint + octet_length(attribution_json)::bigint + 256), 0)::bigint
             FROM (
               SELECT snapshot_json, attribution_json
               FROM metadata_events
               WHERE project_id = $1 AND event_id > $2
               ORDER BY event_id LIMIT $3
             ) s",
        )?;
        let bytes: i64 = pg
            .client
            .query_one(&budget_stmt, &[&pid, &after_i64, &(limit as i64)])?
            .get(0);
        if bytes > 4 * 1024 * 1024 {
            return Err(AppError::ResponseLimit(
                "project history exceeds the response budget; request a smaller page".into(),
            ));
        }

        let stmt = pg.cached_query(
            "project_history_page",
            "SELECT event_id, operation, created_ms, snapshot_json, attribution_json
             FROM metadata_events
             WHERE project_id = $1 AND event_id > $2
             ORDER BY event_id LIMIT $3",
        )?;
        let fetch = (limit + 1) as i64;
        let rows = pg.client.query(&stmt, &[&pid, &after_i64, &fetch])?;
        let has_more = rows.len() > limit;
        let mut items = Vec::with_capacity(rows.len().min(limit));
        for row in rows.into_iter().take(limit) {
            let snap_text: &str = row.get(3);
            let attr_text: &str = row.get(4);
            let snapshot: JsonValue = serde_json::from_str(snap_text)?;
            let attribution: Attribution = serde_json::from_str(attr_text)?;
            items.push(MetadataEvent {
                event_id: row.get::<_, i64>(0) as u64,
                operation: row.get(1),
                created_ms: row.get(2),
                snapshot,
                attribution,
            });
        }
        let next_after = if has_more {
            items.last().map(|e| e.event_id)
        } else {
            None
        };
        let page = Pagination {
            items,
            has_more,
            next_after,
        };
        Ok((
            project_key,
            CommandPayload::ProjectHistory {
                items: page.items,
                has_more: page.has_more,
                next_after: page.next_after,
            },
        ))
    }

    pub(super) fn download_attachment(
        &self,
        project: Uuid,
        task: u64,
        attachment_id: u64,
        task_ref: Option<&str>,
    ) -> Result<Download> {
        let pid = project.to_string();
        let mut pg = self.lock_conn()?;
        let stmt = pg.cached_query(
            "download_attachment",
            "SELECT p.project_key, a.attachment_id, a.name, a.kind, a.media_type,
                    b.original_size, b.stored_size, b.content_sha256,
                    a.added_ms, a.detached_ms, b.envelope
             FROM project p
             LEFT JOIN task_attachments a
               ON a.project_id = p.project_id AND a.task_id = $2 AND a.attachment_id = $3
             LEFT JOIN attachment_blobs b
               ON b.project_id = a.project_id AND b.blob_id = a.blob_id
             WHERE p.project_id = $1",
        )?;
        let row = pg
            .client
            .query_opt(&stmt, &[&pid, &(task as i64), &(attachment_id as i64)])?
            .ok_or_else(|| AppError::NotFound("unknown server project".into()))?;
        let project_key: Option<String> = row.get(0);
        if let Some(reference) = task_ref {
            if Self::resolve_ref_pg(&mut pg, project, project_key.as_deref(), reference)? != task {
                return Err(AppError::validation(
                    "task reference does not match the route ID",
                ));
            }
        }
        let Some(aid) = row.get::<_, Option<i64>>(1) else {
            return Err(AppError::NotFound(format!(
                "attachment A{attachment_id} does not belong to task {task}"
            )));
        };
        let aid = aid as u64;
        let record = AttachmentRecord {
            attachment: AttachmentSummary {
                id: aid,
                display_id: format!("A{aid}"),
                name: row.get(2),
                kind: row.get(3),
                media_type: row.get(4),
                original_size: row.get::<_, i64>(5) as u64,
                stored_size: row.get::<_, i64>(6) as u64,
                sha256: row.get(7),
                added_ms: row.get(8),
            },
            detached_ms: row.get(9),
        };
        let envelope: Vec<u8> = row.get(10);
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
            envelope,
        })
    }
}

fn pg_history_event(row: &postgres::Row, include_snapshot: bool) -> Result<HistoryEvent> {
    let snapshot_text: &str = row.get(6);
    let prev_snapshot: Option<&str> = row.get(8);
    let attribution_text: Option<&str> = row.get(7);
    let attribution = attribution_text.map(serde_json::from_str).transpose()?;
    let changed_fields = compute_changed_fields(snapshot_text, prev_snapshot);
    Ok(HistoryEvent {
        event_id: row.get::<_, i64>(0) as u64,
        task_id: row.get::<_, Option<i64>>(1).map(|v| v as u64),
        entity_type: row.get(2),
        operation: row.get(3),
        resulting_version: row.get(4),
        created_ms: row.get(5),
        attribution,
        changed_fields,
        snapshot_json: include_snapshot.then(|| snapshot_text.to_owned()),
    })
}

fn compute_changed_fields(current: &str, previous: Option<&str>) -> Option<Vec<String>> {
    let previous = previous?;
    let Ok(JsonValue::Object(cur)) = serde_json::from_str::<JsonValue>(current) else {
        return None;
    };
    let Ok(JsonValue::Object(prev)) = serde_json::from_str::<JsonValue>(previous) else {
        return None;
    };
    let mut fields = Vec::new();
    for field in HISTORY_FIELDS {
        if let (Some(cv), Some(pv)) = (cur.get(field), prev.get(field)) {
            if !cv.is_null() && !pv.is_null() && cv != pv {
                fields.push(field.to_owned());
            }
        }
    }
    Some(fields)
}

// TEMP triggers are connection-local. Savepoint rollback undoes their rows,
// including changes made by a rejected multi-step mutation.
pub(super) fn track(s: &Connection) -> Result<()> {
    let mut batch = String::from(
        "CREATE TEMP TABLE dirty(tbl TEXT,r INTEGER,PRIMARY KEY(tbl,r));
         CREATE TEMP TABLE edges(task_id INTEGER PRIMARY KEY);
         INSERT INTO dirty SELECT 'project',rowid FROM project;",
    );
    for &name in TRACKED_DATA {
        for (op, side) in [("INSERT", "new"), ("UPDATE", "new"), ("DELETE", "old")] {
            let body = if matches!(name, "dependencies" | "task_labels") {
                format!("INSERT OR IGNORE INTO edges VALUES({side}.task_id);")
            } else if op == "DELETE" {
                "SELECT RAISE(ABORT,'unexpected removal from ledger');".to_string()
            } else {
                format!("INSERT OR IGNORE INTO dirty VALUES('{name}',new.rowid);")
            };
            batch.push_str(&format!(
                "CREATE TEMP TRIGGER track_{name}_{op} AFTER {op} ON main.{name} BEGIN {body} END;"
            ));
        }
    }
    s.execute_batch(&batch)?;
    Ok(())
}

pub(super) struct PendingReceipt<'a> {
    pub identity: &'a ReceiptIdentity,
    pub payload_sha256: &'a str,
    pub status: u16,
    pub response_json: &'a str,
}

pub(super) fn commit(
    pg: &Authority,
    store: &Store,
    catalog: Option<&str>,
    receipt: Option<PendingReceipt<'_>>,
    envelopes: Option<&HashMap<String, &[u8]>>,
) -> Result<()> {
    let scope = store.project_id.to_string();
    let s = &store.conn;
    let edge_ids = s
        .prepare("SELECT task_id FROM edges")?
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    // Pre-check which tracked tables have dirty rows before acquiring the PG
    // connection mutex, minimizing time holding the global PG lock.
    let mut dirty_tables: Vec<&'static str> = Vec::new();
    for &name in TRACKED_DATA {
        if matches!(name, "dependencies" | "task_labels") {
            if !edge_ids.is_empty() {
                dirty_tables.push(name);
            }
        } else if s.query_row(
            "SELECT EXISTS(SELECT 1 FROM dirty WHERE tbl=?1)",
            [name],
            |r| r.get::<_, bool>(0),
        )? {
            dirty_tables.push(name);
        }
    }
    let has_new_events = dirty_tables.contains(&"events");
    let has_new_meta = dirty_tables.contains(&"metadata_events");
    let current_project_key: Option<String> = s
        .query_row("SELECT project_key FROM project LIMIT 1", [], |r| {
            r.get::<_, Option<String>>(0)
        })
        .ok()
        .flatten();

    let mut conn = pg.lock_conn()?;
    // Prepare/fetch cached table descriptors & INSERT statements before starting
    // the transaction so they live on PgConn across commits.
    let mut prepared: Vec<(&'static str, Table, Statement)> =
        Vec::with_capacity(dirty_tables.len());
    for &name in &dirty_tables {
        let (t, stmt) = conn.cached_insert(name)?;
        prepared.push((name, t, stmt));
    }
    let del_deps = if !edge_ids.is_empty() {
        Some(conn.cached_query(
            "del_dependencies",
            "DELETE FROM dependencies WHERE project_id=$1 AND task_id=ANY($2)",
        )?)
    } else {
        None
    };
    let del_labels = if !edge_ids.is_empty() {
        Some(conn.cached_query(
            "del_task_labels",
            "DELETE FROM task_labels WHERE project_id=$1 AND task_id=ANY($2)",
        )?)
    } else {
        None
    };
    let ins_receipt = if receipt.is_some() {
        Some(conn.cached_query(
            "ins_mutation_receipt",
            "INSERT INTO mutation_receipts(project_id,request_id,actor_id,installation_id,route,payload_sha256,status,response_json)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8)",
        )?)
    } else {
        None
    };
    let ins_catalog = if catalog.is_some() {
        Some(conn.cached_query("ins_catalog_project", "INSERT INTO projects VALUES ($1,$2)")?)
    } else {
        None
    };

    let mut tx = conn.client.transaction()?;
    for (name, t, statement) in prepared {
        let filter = if name == "dependencies" {
            if let Some(ref del) = del_deps {
                tx.execute(del, &[&scope, &edge_ids])?;
            }
            "WHERE task_id IN (SELECT task_id FROM edges)".to_owned()
        } else if name == "task_labels" {
            if let Some(ref del) = del_labels {
                tx.execute(del, &[&scope, &edge_ids])?;
            }
            "WHERE task_id IN (SELECT task_id FROM edges)".to_owned()
        } else {
            format!("WHERE rowid IN (SELECT r FROM dirty WHERE tbl='{name}')")
        };
        t.source(s, &scope, &filter, false, envelopes, |values| {
            if tx.execute(&statement, values)? != 1 {
                return Err(bad("ledger write did not affect one row"));
            }
            Ok(())
        })?;
    }
    if let (Some(r), Some(stmt)) = (receipt, ins_receipt) {
        let req_id = r.identity.request_id.to_string();
        let inst_id = r.identity.installation_id.to_string();
        let status = i64::from(r.status);
        tx.execute(
            &stmt,
            &[
                &scope,
                &req_id,
                &r.identity.actor_id,
                &inst_id,
                &r.identity.route,
                &r.payload_sha256,
                &status,
                &r.response_json,
            ],
        )?;
    }
    if let (Some(name), Some(stmt)) = (catalog, ins_catalog) {
        tx.execute(&stmt, &[&scope, &name])?;
    }
    // Once COMMIT is sent its outcome may be unknown. Never reuse a possibly
    // stale projection. The service manager restarts and rebuilds from PostgreSQL.
    let publish = || -> std::result::Result<(), ServiceError> {
        tx.commit()?;
        // Prune newly committed cold event snapshots from the disposable SQLite
        // projection BEFORE committing locally so tmpfs never grows monotonically.
        // Drop temp delete triggers first so pruning does not trip them.
        if has_new_events {
            s.execute_batch(
                "DROP TRIGGER IF EXISTS temp.track_events_DELETE;
                 DROP TRIGGER IF EXISTS temp.track_events_UPDATE;
                 DELETE FROM events WHERE event_id < (SELECT MAX(event_id) FROM events);
                 UPDATE events SET task_id=NULL, entity_type='watermark', operation='watermark',
                     resulting_version=0, created_ms=0, snapshot_json='{}', attribution_json=NULL;",
            )?;
        }
        if has_new_meta {
            s.execute_batch(
                "DROP TRIGGER IF EXISTS temp.track_metadata_events_DELETE;
                 DELETE FROM metadata_events
                  WHERE event_id NOT IN (
                      SELECT event_id FROM (
                          SELECT event_id FROM metadata_events WHERE operation='viewer-archive' ORDER BY event_id DESC LIMIT 1
                      )
                      UNION
                      SELECT event_id FROM (
                          SELECT event_id FROM metadata_events WHERE operation='create' ORDER BY event_id DESC LIMIT 1
                      )
                  );",
            )?;
        }
        s.execute_batch("COMMIT")?;
        if let Some(name) = catalog {
            OwnedServer::connect_at(pg.cache.path())?.execute(
                "INSERT INTO projects VALUES (?1,?2)",
                [scope.as_str(), name],
            )?;
            pg.mark_catalogued(store.project_id);
        }
        let needs_key_sync = catalog.is_some()
            || pg
                .project_keys
                .read()
                .map(|map| match current_project_key.as_deref() {
                    Some(k) => map.get(k).map(|(id, _)| *id) != Some(store.project_id),
                    None => map.values().any(|(id, _)| *id == store.project_id),
                })
                .unwrap_or(false);
        if needs_key_sync {
            let project_name = if let Some(name) = catalog {
                Some(name.to_owned())
            } else {
                OwnedServer::connect_at(pg.cache.path()).ok().and_then(|c| {
                    c.query_row(
                        "SELECT name FROM projects WHERE project_id=?1",
                        [scope.as_str()],
                        |r| r.get::<_, String>(0),
                    )
                    .ok()
                })
            };
            pg.sync_project_key(store.project_id, current_project_key, project_name);
        }
        Ok(())
    };
    if publish().is_err() {
        eprintln!("uncertain commit, restart required for receipt reconciliation");
        std::process::exit(5);
    }
    Ok(())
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
        tx.commit()?;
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
        tx.commit()?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_cache_evicts_lru_idle_and_skips_pinned_slots() {
        let dir = tempfile::tempdir().unwrap();
        let cache = ProjectionCache::with_max_bytes(300);
        let p1 = Uuid::new_v4();
        let p2 = Uuid::new_v4();
        let p3 = Uuid::new_v4();
        let p4 = Uuid::new_v4();

        for (id, bytes) in [(p1, 100u64), (p2, 100), (p3, 100), (p4, 100)] {
            let pdir = dir.path().join("projects").join(id.to_string());
            std::fs::create_dir_all(&pdir).unwrap();
            std::fs::write(pdir.join("TASKS.sqlite"), b"dummy").unwrap();
            let slot = cache.slot(id).unwrap();
            slot.bytes.store(bytes, Ordering::Relaxed);
            slot.materialized.store(true, Ordering::Release);
        }

        // Order by last_used: p1 (oldest, pinned) < p2 (oldest idle) < p3 (newer idle) < p4 (keep).
        let s1 = cache.slot(p1).unwrap();
        let _pinned = s1.lifecycle.read_owned();
        s1.last_used.store(1, Ordering::Relaxed);
        let s2 = cache.slot(p2).unwrap();
        s2.last_used.store(2, Ordering::Relaxed);
        let s3 = cache.slot(p3).unwrap();
        s3.last_used.store(3, Ordering::Relaxed);
        let s4 = cache.slot(p4).unwrap();
        s4.last_used.store(4, Ordering::Relaxed);

        // Total is 400 > 300; evicting with keep=p4 must skip pinned p1,
        // evict older idle p2, and retain newer idle p3 and kept p4.
        cache.evict_if_needed(dir.path(), p4);
        assert!(
            s1.materialized.load(Ordering::Acquire),
            "pinned slot must not be evicted"
        );
        assert!(dir.path().join("projects").join(p1.to_string()).exists());

        assert!(
            !s2.materialized.load(Ordering::Acquire),
            "oldest idle slot p2 must be evicted to satisfy budget"
        );
        assert!(!dir.path().join("projects").join(p2.to_string()).exists());

        assert!(
            s3.materialized.load(Ordering::Acquire),
            "newer idle slot p3 must be retained once budget is satisfied"
        );
        assert!(dir.path().join("projects").join(p3.to_string()).exists());

        // Once the reader finishes, evict_idle frees all remaining slots.
        drop(_pinned);
        cache.evict_idle(dir.path());
        assert!(!s1.materialized.load(Ordering::Acquire));
        assert!(!s3.materialized.load(Ordering::Acquire));
        assert!(!s4.materialized.load(Ordering::Acquire));
        assert!(!dir.path().join("projects").join(p1.to_string()).exists());
        assert!(!dir.path().join("projects").join(p3.to_string()).exists());
        assert!(!dir.path().join("projects").join(p4.to_string()).exists());
    }
}
