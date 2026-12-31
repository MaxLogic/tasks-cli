//! Offline, leased administration. The original PostgreSQL layout predates
//! version tracking. A missing marker is accepted only by explicit migration.
use super::{bad, connect, Result};
use postgres::{Client, GenericClient, Transaction};
use std::path::Path;
use uuid::Uuid;

const CURRENT: i32 = 5;

pub fn initialize(file: &Path) -> Result<Uuid> {
    let mut db = connect(file)?;
    let mut tx = db.transaction()?;
    if tx
        .query_one(
            "SELECT EXISTS(SELECT FROM pg_class WHERE relnamespace=quote_ident(current_schema())::regnamespace
          AND relkind IN ('r','p','v','m','f','S'))",
            &[],
        )?
        .get::<_, bool>(0)
    {
        return Err(bad(
            "admin init requires an empty schema; use admin migrate for an existing authority",
        ));
    }
    tx.batch_execute(include_str!("../postgres.sql"))?;
    let id = Uuid::new_v4();
    tx.execute(
        "INSERT INTO server_identity VALUES (1,$1)",
        &[&id.to_string()],
    )?;
    tx.execute(
        "INSERT INTO admin_events VALUES (1,'initialize',NULL,$1,NULL,
         to_char(now() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'))",
        &[&whoami::account().ok()],
    )?;
    upgrade(&mut tx)?;
    tx.commit()?;
    Ok(id)
}

pub fn migrate(file: &Path) -> Result<serde_json::Value> {
    let mut db = connect(file)?;
    let mut tx = db.transaction()?;
    let id = upgrade(&mut tx)?;
    tx.commit()?;
    Ok(serde_json::json!({"server_id":id, "schema_version":CURRENT}))
}

fn version(db: &mut impl GenericClient) -> Result<Option<i32>> {
    if !db
        .query_one("SELECT to_regclass('tasks_schema') IS NOT NULL", &[])?
        .get::<_, bool>(0)
    {
        return Ok(None);
    }
    let row = db.query_one("SELECT version FROM tasks_schema WHERE singleton", &[])?;
    Ok(Some(row.try_get(0)?))
}

fn identity(db: &mut impl GenericClient) -> Result<Uuid> {
    let row = db.query_one(
        "SELECT server_id FROM server_identity WHERE singleton=1",
        &[],
    )?;
    Uuid::parse_str(row.try_get(0)?)
        .ok()
        .filter(|id| !id.is_nil())
        .ok_or_else(|| bad("invalid PostgreSQL authority identity"))
}

pub(super) fn check(db: &mut Client) -> Result<Uuid> {
    if version(db)? != Some(CURRENT) {
        return Err(bad(
            "unsupported authority schema; back up and run admin migrate with a compatible server",
        ));
    }
    validate_layout(db)?;
    validate_indexes(db)?;
    validate_replays(db)?;
    validate_history(db)?;
    identity(db)
}

fn validate_history(db: &mut impl GenericClient) -> Result<()> {
    let installed: bool = db
        .query_one(
            "SELECT to_regprocedure('task_history_changes(text,text)') IS NOT NULL",
            &[],
        )?
        .try_get(0)?;
    if !installed {
        return Err(bad(
            "missing task history function; verify the PostgreSQL restore",
        ));
    }
    Ok(())
}

fn validate_indexes(db: &mut impl GenericClient) -> Result<()> {
    // IF NOT EXISTS alone accepts a failed concurrent build or a name collision.
    let usable: bool = db.query_one(
        "SELECT EXISTS(SELECT FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid
          JOIN pg_am a ON a.oid=c.relam
          WHERE i.indexrelid=to_regclass('task_events') AND i.indrelid='events'::regclass
            AND i.indisvalid AND i.indisready AND i.indpred IS NULL AND a.amname='btree'
            AND i.indnkeyatts=3 AND pg_get_indexdef(c.oid,1,true)='project_id'
            AND pg_get_indexdef(c.oid,2,true)='task_id' AND pg_get_indexdef(c.oid,3,true)='event_id')",
        &[],
    )?.get(0);
    if !usable {
        return Err(bad("missing or invalid task_events index; rebuild it on events(project_id,task_id,event_id) and run admin migrate"));
    }
    let search: bool = db.query_one(
        "SELECT EXISTS(SELECT FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid
          JOIN pg_am a ON a.oid=c.relam
          WHERE i.indexrelid=to_regclass('task_search_terms') AND i.indrelid=to_regclass('task_search')
            AND i.indisvalid AND i.indisready AND i.indpred IS NULL AND a.amname='gin'
            AND i.indnkeyatts=2 AND pg_get_indexdef(c.oid,1,true)='document'
            AND pg_get_indexdef(c.oid,2,true)='(ARRAY[project_id])')
         AND EXISTS(SELECT FROM pg_trigger WHERE tgrelid='tasks'::regclass
            AND tgname='update_search' AND tgenabled IN ('O','A'))",
        &[],
    )?.get(0);
    if !search {
        return Err(bad(
            "incomplete search index or trigger; verify the PostgreSQL restore",
        ));
    }
    Ok(())
}

fn validate_replays(db: &mut impl GenericClient) -> Result<()> {
    // Refuse to serve a partial restore or mismatched replay accounting.
    let valid: bool = db
        .query_one(
            "SELECT (SELECT count(*) FROM pg_trigger
            WHERE tgrelid='replay_nonces'::regclass AND tgenabled IN ('O','A')
            AND tgname IN ('count_replay_additions','count_replay_deletions',
                           'count_replay_reset','keep_replay_owner')) = 4
         AND NOT EXISTS (
            SELECT FROM replay_usage FULL JOIN (
                SELECT credential_id, count(*) actual FROM replay_nonces GROUP BY credential_id
            ) n USING(credential_id) WHERE entries IS DISTINCT FROM actual
         )",
            &[],
        )?
        .get(0);
    if !valid {
        return Err(bad(
            "inconsistent PostgreSQL replay counts or triggers; verify the restore",
        ));
    }
    Ok(())
}

fn validate_layout(db: &mut impl GenericClient) -> Result<()> {
    // Reject partial restores before marking them as suitable for service.
    let valid: bool = db
        .query_one(
            "SELECT NOT EXISTS (
          SELECT FROM unnest(ARRAY['credentials','replay_nonces','admin_events','project',
             'projects','tasks','dependencies','task_labels','events','metadata_events',
             'imports','mutation_receipts','attachment_blobs','task_attachments','links',
             'link_receipts','directory']) AS t(name) WHERE to_regclass(name) IS NULL
        ) AND NOT EXISTS (
          SELECT FROM unnest(ARRAY['events','admin_events','metadata_events','imports',
             'mutation_receipts','link_receipts','attachment_blobs']) AS t(name)
          WHERE NOT EXISTS (SELECT FROM pg_trigger WHERE tgrelid=to_regclass(name)
             AND tgname='immutable' AND tgenabled IN ('O','A'))
        )",
            &[],
        )?
        .get(0);
    if !valid {
        return Err(bad(
            "incomplete PostgreSQL authority; verify the backup and restore all objects",
        ));
    }
    Ok(())
}

pub(super) fn upgrade(tx: &mut Transaction<'_>) -> Result<Uuid> {
    let id = identity(tx)?;
    let version = version(tx)?;
    if version.is_some_and(|v| !(1..=CURRENT).contains(&v)) {
        return Err(bad("unsupported PostgreSQL authority schema version"));
    }
    validate_layout(tx)?;
    if version.is_none() {
        tx.batch_execute(
            "CREATE INDEX IF NOT EXISTS task_events ON events(project_id,task_id,event_id);
             CREATE TABLE tasks_schema(singleton boolean PRIMARY KEY CHECK(singleton), version integer NOT NULL);
             INSERT INTO tasks_schema VALUES(true,1);"
        )?;
    }
    if version.unwrap_or(0) < 2 {
        tx.batch_execute(
            "CREATE INDEX task_priority_page ON tasks(project_id,priority,id);
             CREATE INDEX task_status_page ON tasks(project_id,status,priority,id);
             CREATE INDEX dependency_children ON dependencies(project_id,depends_on_id,task_id);
             CREATE INDEX label_tasks ON task_labels(project_id,label,task_id);
             CREATE INDEX attachment_page ON task_attachments(project_id,task_id,attachment_id);
             UPDATE tasks_schema SET version=2;",
        )?;
    }
    if version.unwrap_or(0) < 3 {
        // Building the derived index for an existing authority is offline
        // maintenance and may legitimately exceed the HTTP statement timeout.
        tx.batch_execute("SET LOCAL statement_timeout = 0")?;
        tx.batch_execute(include_str!("search.sql"))?;
    }
    if version.unwrap_or(0) < 4 {
        tx.batch_execute(include_str!("replay.sql"))?;
    }
    if version.unwrap_or(0) < 5 {
        tx.batch_execute(include_str!("history.sql"))?;
    }
    validate_indexes(tx)?;
    validate_replays(tx)?;
    validate_history(tx)?;
    Ok(id)
}
