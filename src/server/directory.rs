//! Cross-project operations use stable UUIDs and project-local numbers.
use super::{
    api,
    postgres::{Authority, PgConn},
    receipts::{self, ReceiptIdentity, ReceiptResponse},
    signatures::AuthenticatedRequest,
    ServiceError,
};
use crate::{
    model::{parse_project_key, parse_task_ref, render_keyed_task_id},
    AppError,
};
use http::{Method, Uri};
use postgres::{types::Type, Transaction};
use serde_json::{json, Value};

type Result<T> = std::result::Result<T, AppError>;
fn output(data: Value, text: String) -> Result<Value> {
    let reply = json!({"output":{"schema_version":1,"project_id":null,"data":data},"text":text});
    api::bounded_json(&reply)?;
    Ok(reply)
}

fn projects(db: &Authority, uri: &Uri) -> Result<Value> {
    let key = uri
        .query()
        .map(|q| {
            q.strip_prefix("key=")
                .ok_or_else(|| AppError::validation("expected a project key"))
                .and_then(|k| parse_project_key(k).map_err(AppError::validation))
        })
        .transpose()?;
    // Aggregate tasks per project before joining the directory view so
    // archived-watermark subqueries execute once per project, not per task row.
    let rows = db.read_rows(
        "WITH task_counts AS (
           SELECT project_id,
                  count(*) AS total,
                  count(*) FILTER (WHERE status NOT IN ('done','cancelled')) AS open
           FROM tasks
           GROUP BY project_id
         )
         SELECT d.project_id, d.name, d.project_key, d.archived,
                COALESCE(tc.total, 0), COALESCE(tc.open, 0)
         FROM directory d
         LEFT JOIN task_counts tc USING (project_id)
         WHERE $1::text IS NULL OR d.project_key = $1
         ORDER BY d.project_key, d.name, d.project_id
         LIMIT 10001",
        &[(&key, Type::TEXT)],
    )?;
    if rows.len() > 10000 {
        return Err(AppError::ResponseLimit(
            "directory exceeds 10000 projects; select a key".into(),
        ));
    }
    if key.is_some() && rows.is_empty() {
        return Err(AppError::NotFound("unknown project key".into()));
    }
    let mut items = Vec::with_capacity(rows.len());
    let mut text = String::new();
    for row in rows {
        let (id, name, key, archived, total, open): (&str, &str, Option<&str>, bool, i64, i64) = (
            row.get(0),
            row.get(1),
            row.get(2),
            row.get(3),
            row.get(4),
            row.get(5),
        );
        items.push(json!({"project_id":id,"name":name,"project_key":key,"archived":archived,"task_count":total,"open_count":open}));
        text.push_str(&format!(
            "{}\t{name}\t{id}\t{open}/{total} open{}\n",
            key.unwrap_or("-"),
            if archived { " (archived)" } else { "" }
        ));
    }
    output(json!({"command":"projects","items":items}), text)
}

fn report(db: &Authority, uri: &Uri) -> Result<Value> {
    let mut args = std::collections::HashMap::new();
    for pair in uri
        .query()
        .unwrap_or_default()
        .split('&')
        .filter(|v| !v.is_empty())
    {
        let (name, value) = pair
            .split_once('=')
            .ok_or_else(|| AppError::validation("invalid report argument"))?;
        let n = value
            .parse::<u32>()
            .map_err(|_| AppError::validation("report arguments must be unsigned integers"))?;
        if !matches!(
            name,
            "hours" | "limit" | "changes_offset" | "decisions_offset"
        ) || args.insert(name, i64::from(n)).is_some()
        {
            return Err(AppError::validation("unknown or duplicate report argument"));
        }
    }
    let hours = *args.get("hours").unwrap_or(&24);
    let limit = *args.get("limit").unwrap_or(&50);
    let start = *args.get("changes_offset").unwrap_or(&0);
    let decisions_start = *args.get("decisions_offset").unwrap_or(&0);
    if !(1..=8760).contains(&hours) || !(1..=200).contains(&limit) {
        return Err(AppError::validation(
            "hours must be 1..8760 and limit 1..200",
        ));
    }
    let n = limit + 1;
    let (changes, decisions) = db.reader()?.run(|reader| {
        let mut tx = reader.transaction()?;
        let changes = tx.query_typed(
            "SELECT c.project_id, c.name, p.project_key, t.id, t.title,
                e.event_id, e.resulting_version, e.created_ms, e.operation
         FROM events e
         JOIN tasks t ON (t.project_id, t.id) = (e.project_id, e.task_id)
         JOIN projects c ON c.project_id = e.project_id
         JOIN project p ON p.project_id = e.project_id
         WHERE e.created_ms >= (extract(epoch from now())*1000)::bigint - $1::bigint*3600000
         ORDER BY e.created_ms DESC, e.project_id, e.event_id DESC
         LIMIT $2 OFFSET $3",
            &[(&hours, Type::INT8), (&n, Type::INT8), (&start, Type::INT8)],
        )?;
        let decisions = tx.query_typed(
            "WITH dir AS MATERIALIZED (
           SELECT project_id, name, project_key FROM directory WHERE NOT archived
         )
         SELECT d.project_id, d.name, d.project_key, t.id, t.title, t.status
         FROM task_labels l
         JOIN tasks t ON (t.project_id, t.id) = (l.project_id, l.task_id)
         JOIN dir d ON d.project_id = t.project_id
         WHERE l.label = 'needs-human' AND t.status NOT IN ('done','cancelled')
         ORDER BY t.priority, t.updated_ms, d.project_id, t.id
         LIMIT $1 OFFSET $2",
            &[(&n, Type::INT8), (&decisions_start, Type::INT8)],
        )?;
        tx.commit()?;
        Ok((changes, decisions))
    })?;
    let mut data = json!({"command":"report","hours":hours});
    let mut text = String::new();
    for (name, heading, rows, offset) in [
        (
            "decisions",
            "Awaiting a human decision".to_owned(),
            decisions,
            decisions_start,
        ),
        (
            "changes",
            format!("Changes in the last {hours} hours"),
            changes,
            start,
        ),
    ] {
        let more = rows.len() > limit as usize;
        text.push_str(&format!("{heading}\n"));
        let mut items = vec![];
        for row in rows.iter().take(limit as usize) {
            let (pid, project, key, id, title): (&str, &str, Option<&str>, i64, &str) =
                (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4));
            let display = render_keyed_task_id(key, id as u64);
            let mut item = json!({"project_id":pid,"project_name":project,"project_key":key,"id":id,"display_id":display,"title":title});
            let detail = if name == "changes" {
                let (event, v, ms, op): (i64, i64, i64, &str) =
                    (row.get(5), row.get(6), row.get(7), row.get(8));
                item["event_id"] = event.into();
                item["version"] = v.into();
                item["changed_ms"] = ms.into();
                item["operation"] = op.into();
                format!("{op} v{v} event {event}")
            } else {
                let status: &str = row.get(5);
                item["status"] = status.into();
                status.to_owned()
            };
            text.push_str(&format!("{project}\t{display}\t{detail}\t{title}\n"));
            items.push(item);
        }
        if items.is_empty() {
            text.push_str("None\n");
        }
        if more {
            text.push_str(&format!(
                "More available with --{name}-offset {}\n",
                offset + limit
            ));
        }
        data[name] = items.into();
        data[format!("{name}_more")] = more.into();
    }
    output(data, text)
}
type Task = (String, i64);
fn resolve(tx: &mut Transaction<'_>, input: &str) -> Result<Task> {
    let key = crate::cli::qualified_task(input).map_err(AppError::validation)?;
    let task = parse_task_ref(&key).map_err(AppError::validation)?;
    let id = task.id as i64;
    let project=tx.query_opt("SELECT t.project_id FROM tasks t JOIN directory d USING(project_id) WHERE d.project_key=$1 AND t.id=$2",&[&task.key,&id])?
        .ok_or_else(||AppError::NotFound(format!("unknown task {key}")))?;
    Ok((project.get(0), id))
}
fn links(pg: &mut PgConn, input: &str) -> Result<Value> {
    let source = crate::cli::qualified_task(input).map_err(AppError::validation)?;
    let task = parse_task_ref(&source).map_err(AppError::validation)?;
    let id = task.id as i64;
    let resolve_stmt = pg.cached_query(
        "resolve_qualified_task",
        "SELECT t.project_id FROM tasks t
         JOIN projects c USING (project_id)
         JOIN project p USING (project_id)
         WHERE p.project_key = $1 AND t.id = $2",
    )?;
    let project_row = pg
        .client
        .query_opt(&resolve_stmt, &[&task.key, &id])?
        .ok_or_else(|| AppError::NotFound(format!("unknown task {source}")))?;
    let p: String = project_row.get(0);
    let links_stmt = pg.cached_query(
        "links_for_task",
        "SELECT l.id, l.kind, l.url, p.project_key,
                CASE WHEN (l.project_id, l.task_id) = ($1, $2) THEN l.other_task ELSE l.task_id END
         FROM links l
         LEFT JOIN projects c ON c.project_id = CASE WHEN (l.project_id, l.task_id) = ($1, $2) THEN l.other_project ELSE l.project_id END
         LEFT JOIN project p ON p.project_id = c.project_id
         WHERE (l.project_id, l.task_id) = ($1, $2) OR (l.other_project, l.other_task) = ($1, $2)
         ORDER BY l.id LIMIT 1001",
    )?;
    let rows = pg.client.query(&links_stmt, &[&p, &id])?;
    if rows.len() > 1000 {
        return Err(AppError::ResponseLimit("too many links on one task".into()));
    }
    let mut items = Vec::with_capacity(rows.len());
    let mut text = format!("Links for {source}\n");
    for r in rows {
        let (id, kind, url): (i64, &str, Option<String>) = (r.get(0), r.get(1), r.get(2));
        let target = match url {
            Some(url) => url,
            None => render_keyed_task_id(r.get(3), r.get::<_, i64>(4) as u64),
        };
        items.push(json!({"id":id,"kind":kind,"target":target}));
        text.push_str(&format!("{id}\t{kind}\t{target}\n"));
    }
    output(
        json!({"command":"links","source":source,"items":items}),
        text,
    )
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, untagged)]
enum Edit {
    Add {
        source: String,
        kind: String,
        target: String,
    },
    Remove {
        source: String,
        remove: i64,
    },
}
fn edit(tx: &mut Transaction<'_>, value: Value) -> Result<Value> {
    let edit: Edit = serde_json::from_value(value)
        .map_err(|_| AppError::validation("invalid task link request"))?;
    let (command, source, id) = match edit {
        Edit::Remove { source, remove } => {
            let (p, t) = resolve(tx, &source)?;
            if tx.execute("DELETE FROM links WHERE id=$1 AND ((project_id,task_id)=($2,$3) OR (other_project,other_task)=($2,$3))",&[&remove,&p,&t])?!=1{
                return Err(AppError::NotFound("link not found on this task".into()));
            }
            ("unlink", source, remove)
        }
        Edit::Add {
            source,
            kind,
            target,
        } => {
            let mut a = resolve(tx, &source)?;
            let (p, t, url) = match kind.as_str() {
                "relates" => {
                    let mut b = resolve(tx, &target)?;
                    if a == b {
                        return Err(AppError::validation("cannot relate a task to itself"));
                    }
                    if b < a {
                        std::mem::swap(&mut a, &mut b);
                    }
                    (Some(b.0), Some(b.1), None)
                }
                "issue" | "evidence" => {
                    crate::remote::directory::validate_url(&target)?;
                    (None, None, Some(target))
                }
                _ => return Err(AppError::validation("expected relates, issue or evidence")),
            };
            for (project, task) in [(&a.0, a.1)].into_iter().chain(p.as_ref().zip(t)) {
                if tx.query_one("SELECT count(*) FROM links WHERE (project_id,task_id)=($1,$2) OR (other_project,other_task)=($1,$2)",&[project,&task])?.get::<_,i64>(0)>=1000{
                 return Err(AppError::Conflict("task already has 1000 links".into()));
               }
            }
            let row=tx.query_opt("INSERT INTO links(project_id,task_id,kind,other_project,other_task,url) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING RETURNING id",
                &[&a.0,&a.1,&kind,&p,&t,&url])?.ok_or_else(||AppError::Conflict("link already exists".into()))?;
            ("link", source, row.get(0))
        }
    };
    output(
        json!({"command":command,"source":source,"id":id}),
        format!("{command} {id} on {source}\n"),
    )
}
fn write(tx: &mut Transaction<'_>, id: ReceiptIdentity, bytes: &[u8]) -> Result<ReceiptResponse> {
    let value = serde_json::from_slice::<Value>(bytes)
        .map_err(|_| AppError::validation("invalid link JSON"))?;
    let hash = crate::markdown::sha256(&serde_json::to_vec(&value)?);
    let request = id.request_id.to_string();
    let install = id.installation_id.to_string();
    let mut reply=if let Some(row)=tx.query_opt("SELECT actor_id,installation_id,route,payload_sha256,status,response_json FROM link_receipts WHERE request_id=$1",&[&request])?{
       if [0,1,2,3].map(|i|row.get::<_,&str>(i))!=[&id.actor_id,&install,&id.route,&hash]{
           return Err(AppError::Conflict("request ID belongs to another operation".into()));
       }
       ReceiptResponse{status:row.get::<_,i64>(4) as u16,body:serde_json::from_str(row.get(5))?,receipt:None}
    }else{
       let mut inner=tx.transaction()?;
       let response=match edit(&mut inner,value){
          Ok(body)=>{inner.commit()?;ReceiptResponse{status:200,body,receipt:None}},
          Err(e)=>{inner.rollback()?;receipts::refusal(&e).ok_or(e)?}
       };
       tx.execute("INSERT INTO link_receipts(request_id,actor_id,installation_id,route,payload_sha256,status,response_json) VALUES($1,$2,$3,$4,$5,$6,$7)",
          &[&request,&id.actor_id,&install,&id.route,&hash,&i64::from(response.status),&serde_json::to_string(&response.body)?])?;
       response
    };
    reply.receipt = Some(crate::remote::protocol::RequestReceipt {
        request_id: id.request_id,
        route: id.route,
        payload_sha256: hash,
        status: reply.status,
    });
    Ok(reply)
}
pub(super) fn handle(
    db: &Authority,
    auth: &AuthenticatedRequest,
    method: &Method,
    uri: &Uri,
    bytes: &[u8],
) -> std::result::Result<ReceiptResponse, ServiceError> {
    match (method.as_str(), uri.path()) {
        ("GET", "/v1/directory") => api::response(projects(db, uri)),
        ("GET", "/v1/report") => api::response(report(db, uri)),
        ("GET", path) if path.starts_with("/v1/links/") && uri.query().is_none() => {
            let mut pg = db.lock_conn()?;
            api::response(links(&mut pg, &path[10..]))
        }
        ("POST", "/v1/links") if uri.query().is_none() => {
            let id = api::identity(auth, method, uri)?;
            let mut pg = db.lock_conn()?;
            let mut tx = pg.client.transaction()?;
            let reply = match write(&mut tx, id, bytes) {
                Ok(r) => r,
                Err(e) => return api::response(Err(e)),
            };
            super::postgres::commit_write(tx);
            Ok(reply)
        }
        _ => api::response(Err(AppError::validation("invalid directory route"))),
    }
}
