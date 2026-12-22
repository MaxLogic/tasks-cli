//! PostgreSQL owns all persistent rows. A process-private working copy supports
//! the existing FTS5, export and task validation code. It is never reopened.
//! One PostgreSQL session owns the authority lease and all commits. A lost
//! session must never be replaced under an already materialized working copy.
use super::{maintenance, OwnedServer, Registration, ServiceError};
use crate::{
    store::{self, Store},
    AppError,
};
use postgres::{
    binary_copy::BinaryCopyInWriter,
    fallible_iterator::FallibleIterator,
    types::{ToSql, Type},
    Client, NoTls, Transaction,
};
use rusqlite::{params_from_iter, types::Value, Connection};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::{Mutex, MutexGuard},
};
use uuid::Uuid;

type Result<T> = std::result::Result<T, AppError>;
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

pub struct Authority {
    client: Mutex<Client>,
    cache: tempfile::TempDir,
    _lease: crate::storage::ExclusiveLock,
}
impl Authority {
    pub(super) fn lock(&self) -> Result<MutexGuard<'_, Client>> {
        let guard = self
            .client
            .lock()
            .map_err(|_| bad("authority connection unavailable"))?;
        if guard.is_closed() {
            // The session lease is gone. Let the supervisor reacquire it and
            // materialize fresh state rather than reconnecting to stale rows.
            eprintln!("PostgreSQL session closed; restart required");
            std::process::exit(5);
        }
        Ok(guard)
    }
}
fn connect(file: &Path) -> Result<Client> {
    let config = zeroize::Zeroizing::new(std::fs::read_to_string(file)?);
    let mut db = Client::connect(config.trim(), NoTls)?;
    db.batch_execute(
        "SET synchronous_commit=on; SET lock_timeout='10s'; SET statement_timeout='120s'",
    )?;
    if !db
        .query_one(
            "SELECT current_setting('server_version_num')::integer >= 180000",
            &[],
        )?
        .get::<_, bool>(0)
    {
        return Err(bad("PostgreSQL 18 or later is required"));
    }
    if !db
        .query_one("SELECT pg_try_advisory_lock(784182719031)", &[])?
        .get::<_, bool>(0)
    {
        return Err(bad("another tasks authority holds the PostgreSQL lease"));
    }
    Ok(db)
}

struct Table {
    name: &'static str,
    scoped: bool,
    cols: String,
    types: Vec<Type>,
    order: String,
}
impl Table {
    fn describe(tx: &mut Transaction<'_>, name: &'static str) -> Result<Self> {
        let scoped = DATA.contains(&name) && name != "project";
        let s = tx.prepare(&format!("SELECT * FROM {name} LIMIT 0"))?;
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
    fn source(
        &self,
        sqlite: &Connection,
        id: &str,
        filter: &str,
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
        while let Some(row) = rows.next()? {
            let mut values: Vec<Box<dyn ToSql + Sync>> = Vec::new();
            if self.scoped {
                values.push(Box::new(id));
            }
            for (i, t) in self.types.iter().skip(usize::from(self.scoped)).enumerate() {
                let v = row.get::<_, Value>(i)?;
                hash(&mut digest, &v)?;
                values.push(match (t, &v) {
                    (&Type::INT8, Value::Integer(n)) => Box::new(*n),
                    (&Type::TEXT, Value::Text(s)) => Box::new(s.clone()),
                    (&Type::BYTEA, Value::Text(s)) if matches!(self.name, "tasks" | "project") => {
                        Box::new(s.as_bytes().to_vec())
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
        Ok((count, digest.finalize().into()))
    }
    fn read(
        &self,
        tx: &mut Transaction<'_>,
        id: Option<&str>,
        sqlite: Option<&Connection>,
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
            let mut values = Vec::new();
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
                hash(&mut digest, &v)?;
                values.push(v);
            }
            if let Some(s) = insert.as_mut() {
                s.execute(params_from_iter(values))?;
            }
            count += 1;
        }
        Ok((count, digest.finalize().into()))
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
        let proof = self.source(source, scope.unwrap_or_default(), "", |args| {
            Ok(copy.write(args)?)
        })?;
        let count = copy.finish()?;
        if proof.0 != count || self.read(tx, scope, None)? != proof {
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
    let mut db = connect(file)?;
    let (cache, lease) = fresh_cache(root, &mut db)?;
    let mut tx = db.transaction()?;
    let dir = cache.path();
    let mut auth = Connection::open(dir.join("server.sqlite"))?;
    auth.execute_batch(include_str!("schema.sql"))?;
    auth.execute_batch(include_str!("catalog_schema.sql"))?;
    auth.pragma_update(None, "user_version", 2)?;
    let a = auth.transaction()?;
    for name in ["server_identity", "projects"] {
        Table::describe(&mut tx, name)?.read(&mut tx, None, Some(&a))?;
    }
    a.commit()?;
    drop(auth);
    let tables = tables(&mut tx, DATA)?;
    for row in tx
        .query("SELECT project_id FROM project ORDER BY project_id", &[])
        .map_err(AppError::from)?
    {
        let id: String = row.get(0);
        let uuid = Uuid::parse_str(&id).map_err(|_| bad("invalid project UUID"))?;
        store::prepare_server_project(dir, &uuid, &Default::default())?;
        let mut s = Store::open_rw(dir, &id)?;
        let local = s.conn.transaction()?;
        local.execute("DELETE FROM project", [])?;
        for t in &tables {
            t.read(&mut tx, Some(&id), Some(&local))?;
        }
        local.commit()?;
        maintenance::check_db(&s.conn)?;
    }
    tx.commit().map_err(AppError::from)?;
    let mut server = OwnedServer::open(dir)?;
    server.pg = Some(Authority {
        client: Mutex::new(db),
        cache,
        _lease: lease,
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
        let row=self.lock()?.query_opt("SELECT public_key,actor_id,actor_name,installation_id,installation_name FROM credentials WHERE credential_id=$1 AND revoked=0",&[&id.to_string()])?
        .ok_or(ServiceError::Unauthorized("unknown or revoked credential"))?;
        Ok(registration(&row)?)
    }
    pub fn consume(
        &self,
        id: Uuid,
        nonce: &str,
        expires: i64,
        now: i64,
    ) -> std::result::Result<(), ServiceError> {
        let id = id.to_string();
        let mut pg = self.lock()?;
        let mut tx = pg.transaction()?;
        tx.execute(
            "DELETE FROM replay_nonces WHERE expires<$1",
            &[&now.saturating_sub(30)],
        )?;
        if tx
            .query_opt(
                "SELECT 1 FROM credentials WHERE credential_id=$1 AND revoked=0 FOR SHARE",
                &[&id],
            )?
            .is_none()
        {
            return Err(ServiceError::Unauthorized("unknown or revoked credential"));
        }
        let full:bool=tx.query_one("SELECT count(*)>=65536 OR count(*) FILTER(WHERE credential_id=$1)>=4096 FROM replay_nonces",&[&id])?.get(0);
        if full {
            return Err(ServiceError::Capacity);
        }
        if tx.execute(
            "INSERT INTO replay_nonces VALUES($1,$2,$3) ON CONFLICT DO NOTHING",
            &[&id, &nonce, &expires],
        )? != 1
        {
            return Err(ServiceError::Unauthorized(
                "nonce was already used; sign a fresh request",
            ));
        }
        tx.commit()?;
        Ok(())
    }
}

// TEMP triggers are connection-local. Savepoint rollback undoes their rows,
// including changes made by a rejected multi-step mutation.
pub(super) fn track(s: &Connection) -> Result<()> {
    s.execute_batch(
        "CREATE TEMP TABLE dirty(tbl TEXT,r INTEGER,PRIMARY KEY(tbl,r));
    CREATE TEMP TABLE edges(task_id INTEGER PRIMARY KEY);
    INSERT INTO dirty SELECT 'project',rowid FROM project;",
    )?;
    for &name in DATA {
        for (op, side) in [("INSERT", "new"), ("UPDATE", "new"), ("DELETE", "old")] {
            let body = if matches!(name, "dependencies" | "task_labels") {
                format!("INSERT OR IGNORE INTO edges VALUES({side}.task_id);")
            } else if op == "DELETE" {
                "SELECT RAISE(ABORT,'unexpected removal from ledger');".to_string()
            } else {
                format!("INSERT OR IGNORE INTO dirty VALUES('{name}',new.rowid);")
            };
            s.execute_batch(&format!(
                "CREATE TEMP TRIGGER track_{name}_{op} AFTER {op} ON main.{name} BEGIN {body} END;"
            ))?;
        }
    }
    Ok(())
}

pub(super) fn commit(pg: &Authority, store: &Store, catalog: Option<&str>) -> Result<()> {
    let scope = store.project_id.to_string();
    let s = &store.conn;
    let mut client = pg.lock()?;
    let mut tx = client.transaction()?;
    let edge_ids = s
        .prepare("SELECT task_id FROM edges")?
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for &name in DATA {
        let filter = if matches!(name, "dependencies" | "task_labels") {
            if edge_ids.is_empty() {
                continue;
            }
            tx.execute(
                &format!("DELETE FROM {name} WHERE project_id=$1 AND task_id=ANY($2)"),
                &[&scope, &edge_ids],
            )?;
            "WHERE task_id IN (SELECT task_id FROM edges)".to_owned()
        } else {
            if !s.query_row(
                "SELECT EXISTS(SELECT 1 FROM dirty WHERE tbl=?1)",
                [name],
                |r| r.get::<_, bool>(0),
            )? {
                continue;
            }
            format!("WHERE rowid IN (SELECT r FROM dirty WHERE tbl='{name}')")
        };
        let t = Table::describe(&mut tx, name)?;
        let conflict=match name{
      "project"=>"ON CONFLICT(project_id) DO UPDATE SET rules_markdown=excluded.rules_markdown,rules_version=excluded.rules_version,next_task_number=excluded.next_task_number,project_key=excluded.project_key",
      "tasks"=>"ON CONFLICT(project_id,id) DO UPDATE SET title=excluded.title,body=excluded.body,status=excluded.status,version=excluded.version,updated_ms=excluded.updated_ms,priority=excluded.priority",
      "task_attachments"=>"ON CONFLICT(project_id,attachment_id) DO UPDATE SET detached_event_id=excluded.detached_event_id,detached_ms=excluded.detached_ms WHERE task_attachments.detached_event_id IS NULL",
      _=>""
    };
        let params = (1..=t.types.len())
            .map(|n| format!("${n}"))
            .collect::<Vec<_>>()
            .join(",");
        let statement = tx.prepare(&format!("INSERT INTO {name} VALUES({params}) {conflict}"))?;
        t.source(s, &scope, &filter, |values| {
            if tx.execute(&statement, values)? != 1 {
                return Err(bad("ledger write did not affect one row"));
            }
            Ok(())
        })?;
    }
    if let Some(name) = catalog {
        tx.execute("INSERT INTO projects VALUES ($1,$2)", &[&scope, &name])?;
    }
    // Once COMMIT is sent its outcome may be unknown. Never reuse a possibly
    // stale projection. The service manager restarts and rebuilds from PostgreSQL.
    let publish = || -> std::result::Result<(), ServiceError> {
        tx.commit()?;
        s.execute_batch("COMMIT")?;
        if let Some(name) = catalog {
            OwnedServer::connect_at(pg.cache.path())?.execute(
                "INSERT INTO projects VALUES (?1,?2)",
                [scope.as_str(), name],
            )?;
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
        let mut pg = self.lock()?;
        let mut tx = pg.transaction()?;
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
        Ok(id)
    }
    pub(super) fn revoke(&self, id: Uuid) -> std::result::Result<(), ServiceError> {
        let mut pg = self.lock()?;
        let mut tx = pg.transaction()?;
        let row=tx.query_opt("SELECT public_key,actor_id,actor_name,installation_id,installation_name,revoked FROM credentials WHERE credential_id=$1 FOR UPDATE",&[&id.to_string()])?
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
