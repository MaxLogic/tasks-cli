//! Project writes share the leased session. Lock the owner row before allocating
//! project-local IDs. A failed operation rolls back to its savepoint so only a
//! terminal refusal and (for an unknown UUID) its unpublished owner can commit.
mod attachments;
mod tasks;

use super::{bad, reads::integer, Authority, Result};
use crate::{
    model::render_keyed_task_id,
    output::CommandPayload,
    remote::protocol::{CreateProject, RequestReceipt, SetRules},
    server::{
        api::{self, Mutation},
        receipts::{self, ReceiptIdentity, ReceiptResponse},
    },
    viewer, AppError,
};
use postgres::{types::Type, Transaction};
use serde_json::{json, Value};
use uuid::Uuid;

/// A transport failure at COMMIT is ambiguous. Never retry a write, publish a
/// cache change or keep serving with a possibly lost authority lease.
pub(in crate::server) fn commit_write(tx: Transaction<'_>) {
    if tx.commit().is_err() {
        eprintln!("uncertain PostgreSQL commit, restart required for receipt reconciliation");
        std::process::exit(5);
    }
}

pub(in crate::server) struct Write<'a, 'db> {
    db: &'a mut Transaction<'db>,
    project: Uuid,
    pid: String,
    key: Option<String>,
    next_task: i64,
    attribution: String,
    now: i64,
}

impl Authority {
    pub(in crate::server) fn mutate<T>(
        &self,
        project: Uuid,
        identity: &ReceiptIdentity,
        digest: String,
        creating: bool,
        prepared: Result<(String, T)>,
        apply: impl FnOnce(&mut Write<'_, '_>, T) -> Result<Value>,
    ) -> Result<ReceiptResponse> {
        let pid = project.to_string();
        let mut pg = self.lock_conn()?;
        let lookup = pg.receipt_lookup_stmt.clone();
        let mut tx = pg.client.transaction()?;
        if let Some(reply) = Self::prior_receipt(&mut tx, &lookup, &pid, identity, &digest)? {
            tx.rollback()?;
            return Ok(reply);
        }

        // Even a refused request has a durable FK owner. The public catalogue
        // changes only inside a successful create operation.
        let sql =
            "SELECT project_key,next_task_number,EXISTS(SELECT FROM projects WHERE project_id=$1)
             FROM project WHERE project_id=$1 FOR UPDATE";
        let row = tx.query_typed_opt(sql, &[(&pid, Type::TEXT)])?;
        let (key, next_task, published) = if let Some(row) = row {
            (
                row.try_get::<_, Option<String>>(0)?,
                row.try_get::<_, i64>(1)?,
                row.try_get::<_, bool>(2)?,
            )
        } else {
            let sql = "INSERT INTO project(project_id,rules_markdown,rules_version,next_task_number,project_key)
                VALUES($1,'',1,1,NULL)";
            tx.execute_typed(sql, &[(&pid, Type::TEXT)])?;
            (None, 1, false)
        };

        let mut inner = tx.transaction()?;
        let attempt = (|| {
            if !creating && !published {
                return Err(AppError::NotFound("unknown server project".into()));
            }
            let (attribution, input) = prepared?;
            if creating && published {
                return Err(AppError::Conflict(
                    "project UUID already exists; bind to it instead of creating it again".into(),
                ));
            }
            let mut write = Write {
                db: &mut inner,
                project,
                pid: pid.clone(),
                key,
                next_task,
                attribution,
                now: viewer::now_ms(),
            };
            apply(&mut write, input)
        })();
        let mut reply = match attempt {
            Ok(body) => {
                inner.commit()?;
                ReceiptResponse {
                    status: 200,
                    body,
                    receipt: None,
                }
            }
            Err(error) => {
                inner.rollback()?;
                receipts::refusal(&error).ok_or(error)?
            }
        };
        let sql = "INSERT INTO mutation_receipts(project_id,request_id,actor_id,installation_id,route,payload_sha256,status,response_json)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8)";
        tx.execute_typed(
            sql,
            &[
                (&pid, Type::TEXT),
                (&identity.request_id.to_string(), Type::TEXT),
                (&identity.actor_id, Type::TEXT),
                (&identity.installation_id.to_string(), Type::TEXT),
                (&identity.route, Type::TEXT),
                (&digest, Type::TEXT),
                (&i64::from(reply.status), Type::INT8),
                (&serde_json::to_string(&reply.body)?, Type::TEXT),
            ],
        )?;
        commit_write(tx);
        if creating && reply.status == 200 {
            self.mark_catalogued(project);
        }
        reply.receipt = Some(RequestReceipt {
            request_id: identity.request_id,
            route: identity.route.clone(),
            payload_sha256: digest,
            status: reply.status,
        });
        Ok(reply)
    }

    /// Reject a mismatched reference before decoding an upload. The write
    /// rechecks it after taking the project lock in case the key changed.
    pub(in crate::server) fn upload_reference(
        &self,
        project: Uuid,
        task: u64,
        raw: &str,
    ) -> Result<()> {
        let mut pg = self.lock_conn()?;
        let sql =
            "SELECT project_key FROM project JOIN projects USING(project_id) WHERE project_id=$1";
        let row = pg
            .client
            .query_typed_opt(sql, &[(&project.to_string(), Type::TEXT)])?
            .ok_or_else(|| AppError::NotFound("unknown server project".into()))?;
        let key: Option<&str> = row.try_get(0)?;
        check_route(
            Self::resolve_ref_pg(&mut pg.client, project, key, raw)?,
            task,
        )
    }
}

fn check_route(actual: u64, expected: u64) -> Result<()> {
    if actual != expected {
        return Err(AppError::validation(
            "task reference does not match the route ID",
        ));
    }
    Ok(())
}

fn check_version(expected: u64, current: u64) -> Result<()> {
    if expected != current {
        return Err(AppError::VersionConflict { expected, current });
    }
    Ok(())
}

impl Write<'_, '_> {
    fn display(&self, id: u64) -> String {
        render_keyed_task_id(self.key.as_deref(), id)
    }

    fn resolve(&mut self, raw: &str) -> Result<u64> {
        Authority::resolve_ref_pg(self.db, self.project, self.key.as_deref(), raw)
    }

    fn output(&self, data: CommandPayload) -> Result<Value> {
        // Store the exact bounded wire result, including the optional write
        // state. Replays must never read a newer task or a renamed key.
        let (bytes, _) = api::encode_payload_bytes(Some(self.pid.clone()), self.key.clone(), data)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub(in crate::server) fn apply(&mut self, mutation: Mutation) -> Result<Value> {
        let data = match mutation {
            Mutation::Create(v) => self.create(v)?,
            Mutation::Update(id, mut v) => {
                check_route(self.resolve(&v.task_ref)?, id)?;
                if let Some(refs) = v.dependency_refs {
                    if v.changes.deps.is_some() || v.changes.clear_deps {
                        return Err(AppError::validation("conflicting dependency changes"));
                    }
                    v.changes.deps = Some(
                        refs.iter()
                            .map(|s| self.resolve(s))
                            .collect::<Result<_>>()?,
                    );
                }
                self.update(id, v.expect_version, v.changes, false)?
            }
            Mutation::ViewerUpdate(v, _) => self.update(v.id, v.expect_version, v.changes, true)?,
            Mutation::Detach(id, v) => {
                if let Some(raw) = v.task_ref {
                    check_route(self.resolve(&raw)?, id)?;
                }
                self.detach(id, v.expect_version, v.attachments)?
            }
            Mutation::Key(v) => {
                let key = crate::model::parse_project_key(&v.project_key)
                    .map_err(AppError::validation)?;
                let previous = self.key.clone();
                if previous.as_deref() != Some(&key) {
                    self.set_key(key)?;
                    self.metadata(
                        "set-key",
                        json!({"previous_key":previous,"project_key":self.key}),
                    )?;
                }
                CommandPayload::ProjectKey {
                    project_key: self.key.clone(),
                    previous_key: Some(previous),
                }
            }
            Mutation::Rules(v) => CommandPayload::RulesSet {
                version: self.set_rules(v)?,
            },
            Mutation::Archive(v) => CommandPayload::ViewerArchive(viewer::ViewerArchivePayload {
                protocol_version: viewer::PROTOCOL_VERSION,
                archived_at_ms: self.archive(v.archived)?,
            }),
        };
        self.output(data)
    }

    pub(in crate::server) fn create_project(
        &mut self,
        v: CreateProject,
        server_id: Uuid,
    ) -> Result<Value> {
        if v.name.contains('\0') {
            return Err(AppError::validation("project name cannot contain NUL"));
        }
        let key = v
            .project_key
            .as_deref()
            .map(crate::model::parse_project_key)
            .transpose()
            .map_err(AppError::validation)?;
        if let Some(key) = key {
            self.set_key(key)?;
        }
        let sql = "INSERT INTO projects(project_id,name) VALUES($1,$2)";
        self.db
            .execute_typed(sql, &[(&self.pid, Type::TEXT), (&v.name, Type::TEXT)])?;
        self.metadata(
            "create",
            json!({"project_id":self.pid,"name":v.name,"project_key":self.key}),
        )?;
        let mut body = self.output(CommandPayload::Init {
            project_id: self.pid.clone(),
            project_key: self.key.clone(),
            db_path: format!("server:{server_id}"),
        })?;
        body["catalog_name"] = Value::String(v.name);
        Ok(body)
    }

    fn set_key(&mut self, key: String) -> Result<()> {
        let sql = "SELECT project_id FROM project WHERE project_key=$1 AND project_id<>$2";
        if let Some(row) = self
            .db
            .query_typed_opt(sql, &[(&key, Type::TEXT), (&self.pid, Type::TEXT)])?
        {
            let owner: &str = row.try_get(0)?;
            return Err(AppError::Conflict(format!(
                "project key {key} is already used by {owner}"
            )));
        }
        let sql = "UPDATE project SET project_key=$2 WHERE project_id=$1";
        self.db
            .execute_typed(sql, &[(&self.pid, Type::TEXT), (&key, Type::TEXT)])?;
        self.key = Some(key);
        Ok(())
    }

    fn set_rules(&mut self, v: SetRules) -> Result<u64> {
        crate::server::postgres::validation::validate_rules(
            &format!("rules set in project {}", self.pid),
            &v.body,
        )?;
        let sql = "SELECT rules_version,rules_markdown=$2 FROM project WHERE project_id=$1";
        let row = self.db.query_typed_one(
            sql,
            &[(&self.pid, Type::TEXT), (&v.body.as_bytes(), Type::BYTEA)],
        )?;
        let current: i64 = row.try_get(0)?;
        check_version(v.expect_version, current as u64)?;
        if row.try_get::<_, bool>(1)? {
            return Ok(current as u64);
        }
        let sql = "UPDATE project SET rules_markdown=$2,rules_version=rules_version+1 WHERE project_id=$1 RETURNING rules_version";
        let version: i64 = self
            .db
            .query_typed_one(
                sql,
                &[(&self.pid, Type::TEXT), (&v.body.as_bytes(), Type::BYTEA)],
            )?
            .try_get(0)?;
        self.event(
            None,
            "set",
            version as u64,
            json!({"rules_version":version,"rules":v.body}),
        )?;
        Ok(version as u64)
    }

    fn archive(&mut self, archived: bool) -> Result<Option<i64>> {
        let sql = "SELECT coalesce(max(event_id),0),
          (SELECT snapshot_json FROM metadata_events WHERE project_id=$1 AND operation='viewer-archive'
           ORDER BY event_id DESC LIMIT 1) FROM events WHERE project_id=$1";
        let row = self.db.query_typed_one(sql, &[(&self.pid, Type::TEXT)])?;
        let watermark: i64 = row.try_get(0)?;
        let previous = if let Some(raw) = row.try_get::<_, Option<&str>>(1)? {
            let value: Value = serde_json::from_str(raw)?;
            value["archived_at_ms"].as_i64().filter(|_| {
                value["task_event_watermark"]
                    .as_i64()
                    .is_some_and(|n| n >= watermark)
            })
        } else {
            None
        };
        if previous.is_some() == archived {
            return Ok(previous);
        }
        let time = archived.then_some(self.now);
        self.metadata(
            "viewer-archive",
            json!({"archived_at_ms":time,"task_event_watermark":watermark}),
        )?;
        Ok(time)
    }

    fn metadata(&mut self, operation: &str, snapshot: Value) -> Result<()> {
        let sql = "INSERT INTO metadata_events(project_id,event_id,operation,created_ms,snapshot_json,attribution_json)
            SELECT $1,coalesce(max(event_id),0)+1,$2,$3,$4,$5 FROM metadata_events WHERE project_id=$1";
        self.db.execute_typed(
            sql,
            &[
                (&self.pid, Type::TEXT),
                (&operation, Type::TEXT),
                (&self.now, Type::INT8),
                (&snapshot.to_string(), Type::TEXT),
                (&self.attribution, Type::TEXT),
            ],
        )?;
        Ok(())
    }

    fn event(
        &mut self,
        task: Option<u64>,
        operation: &str,
        version: u64,
        snapshot: Value,
    ) -> Result<u64> {
        let kind = if task.is_some() { "task" } else { "rules" };
        let sql = "INSERT INTO events(project_id,event_id,task_id,entity_type,operation,resulting_version,created_ms,snapshot_json,attribution_json)
            SELECT $1,coalesce(max(event_id),0)+1,$2,$3,$4,$5,$6,$7,$8 FROM events WHERE project_id=$1 RETURNING event_id";
        let row = self.db.query_typed_one(
            sql,
            &[
                (&self.pid, Type::TEXT),
                (&task.map(integer).transpose()?, Type::INT8),
                (&kind, Type::TEXT),
                (&operation, Type::TEXT),
                (&integer(version)?, Type::INT8),
                (&self.now, Type::INT8),
                (&snapshot.to_string(), Type::TEXT),
                (&self.attribution, Type::TEXT),
            ],
        )?;
        let id: i64 = row.try_get(0)?;
        u64::try_from(id).map_err(|_| bad("invalid authority event sequence"))
    }
}
