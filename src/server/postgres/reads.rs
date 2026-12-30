//! Project-scoped reads. Resolve references, validate the response budget
//! and fetch each page from the same repeatable-read snapshot.
use super::{bad, Authority, Result};
use crate::{
    model::{
        parse_ledger_task_id, render_keyed_task_id, AttachmentRecord, AttachmentSummary,
        DependencySummary, ListCursor, ShowTask, TaskDetail, TaskStatus, TaskSummary,
        UnlockSummary,
    },
    output::{CommandPayload, ShowPayload},
    remote::protocol::ReadRequest,
    server::postgres::validation::{validate_limit, MAX_SHOW_IDS},
    viewer::{
        self, Direction, Readiness, Scope, TaskItem, TaskQuery, TaskSort, ViewerShowPayload,
        ViewerTasksPayload,
    },
    AppError,
};
use postgres::{types::Type, GenericClient, Row};
use uuid::Uuid;

// All joins include project_id. The planner can stop at the keyset page limit,
// then fetch labels and edges only for those rows.
pub(super) const SUMMARY: &str = r#"
    t.id,t.status,t.version,t.title,t.priority,
    ARRAY(SELECT d.depends_on_id FROM dependencies d
          WHERE d.project_id=t.project_id AND d.task_id=t.id ORDER BY d.depends_on_id) AS deps,
    ARRAY(SELECT l.label FROM task_labels l
          WHERE l.project_id=t.project_id AND l.task_id=t.id ORDER BY l.label COLLATE "C") AS labels,
    (SELECT count(*) FROM task_attachments a WHERE a.project_id=t.project_id AND a.task_id=t.id
          AND a.detached_event_id IS NULL) AS attachments"#;

const RUNNABLE: &str = "t.status IN ('todo','in-progress')
    AND NOT EXISTS(SELECT FROM task_labels l WHERE l.project_id=t.project_id AND l.task_id=t.id AND l.label='needs-human')
    AND NOT EXISTS(SELECT FROM dependencies d JOIN tasks p ON (p.project_id,p.id)=(d.project_id,d.depends_on_id)
        WHERE d.project_id=t.project_id AND d.task_id=t.id AND p.status NOT IN ('done','to-verify'))";

// Fold only ASCII under "C". Keep the needle as bytea, including embedded
// NULs. Text conversion is fast for ordinary UTF-8. Only the exceptional
// bodies need the reversible escape encoding for NULs and backslashes.
const FOLDED_SUBSTRING: &str = r#"(position($2::bytea in convert_to(lower(t.title COLLATE "C"),'UTF8'))>0 OR
    position($2::bytea in CASE WHEN position(decode('00','hex') in t.body)=0
      THEN convert_to(lower(convert_from(t.body,'UTF8') COLLATE "C"),'UTF8')
      ELSE decode(lower(encode(t.body,'escape') COLLATE "C"),'escape') END)>0)"#;

pub(super) fn substring(needle: &[u8]) -> &'static str {
    // ASCII folding changes only letters into other letters. Without any
    // in the needle, search the stored bytes directly, including NULs.
    if needle.iter().any(u8::is_ascii_alphabetic) {
        FOLDED_SUBSTRING
    } else {
        "(position($2::bytea in convert_to(t.title,'UTF8'))>0 OR position($2::bytea in t.body)>0)"
    }
}

pub(super) fn integer(n: u64) -> Result<i64> {
    i64::try_from(n)
        .map_err(|_| AppError::validation("number exceeds the supported signed integer range"))
}

pub(super) fn summary(row: &Row, key: Option<&str>) -> Result<TaskSummary> {
    let id = row.try_get::<_, i64>("id")? as u64;
    Ok(TaskSummary {
        id,
        display_id: render_keyed_task_id(key, id),
        status: TaskStatus::from_row(row.try_get("status")?)
            .ok_or_else(|| bad("invalid stored task status"))?,
        version: row.try_get::<_, i64>("version")? as u64,
        title: row.try_get("title")?,
        priority: row
            .try_get::<_, &str>("priority")?
            .parse()
            .map_err(|_| bad("invalid stored priority"))?,
        deps: row
            .try_get::<_, Vec<i64>>("deps")?
            .into_iter()
            .map(|n| n as u64)
            .collect(),
        labels: row.try_get("labels")?,
        attachment_count: row.try_get::<_, i64>("attachments")? as u64,
    })
}

impl Authority {
    pub(in crate::server) fn task_read(
        &self,
        project: Uuid,
        request: ReadRequest,
    ) -> Result<(Option<String>, CommandPayload)> {
        let ReadRequest::List {
            status,
            after,
            limit,
            label,
            open,
            needs_human,
        } = request
        else {
            // Comparing consecutive large snapshots can reuse memory in a
            // PostgreSQL backend that previously returned a large blob.
            let slot = if matches!(request, ReadRequest::History { event: None, .. }) {
                self.prefer_download_reader()?
            } else {
                self.reader()?
            };
            return slot.run(|reader| {
                let mut tx = reader.transaction()?;
                let result = self.task_snapshot(&mut tx, project, request)?;
                tx.commit()?;
                Ok(result)
            });
        };
        let pid = project.to_string();
        if open && needs_human {
            return Err(AppError::validation(
                "open and needs_human cannot be combined",
            ));
        }
        let cursor = after
            .map(|s| s.parse::<ListCursor>().map_err(AppError::validation))
            .transpose()?;
        let label = crate::labels::filter(label.as_deref())?;
        let limit = validate_limit(limit)?;
        let status = status.map(|v| v.to_string());
        let (priority, id) = cursor.map_or_else(
            || ("P0".to_string(), 0),
            |c| (c.priority.to_string(), c.id as i64),
        );
        let condition = if needs_human {
            "t.status NOT IN ('done','cancelled') AND EXISTS(SELECT FROM task_labels h
                     WHERE h.project_id=t.project_id AND h.task_id=t.id AND h.label='needs-human')"
        } else if status.is_some() {
            "true"
        } else if open {
            "t.status NOT IN ('done','cancelled')"
        } else {
            RUNNABLE
        };
        // The key and the page share one statement snapshot. A left join
        // preserves the project key even when the cursor is past the end.
        let sql = format!(
            "SELECT p.project_key, page.* FROM project p JOIN projects USING(project_id)
             LEFT JOIN (
               SELECT {SUMMARY} FROM tasks t WHERE t.project_id=$1
               AND (t.priority,t.id)>($2,$3) AND ($4 IS NULL OR t.status=$4)
               AND ($5 IS NULL OR EXISTS(SELECT FROM task_labels l
                   WHERE l.project_id=t.project_id AND l.task_id=t.id AND l.label=$5))
               AND {condition} ORDER BY t.priority,t.id LIMIT $6
             ) page ON true
             WHERE p.project_id=$1 ORDER BY page.priority,page.id"
        );
        let mut rows = self.read_rows(
            &sql,
            &[
                (&pid, Type::TEXT),
                (&priority, Type::TEXT),
                (&id, Type::INT8),
                (&status, Type::TEXT),
                (&label, Type::TEXT),
                (&((limit + 1) as i64), Type::INT8),
            ],
        )?;
        let first = rows
            .first()
            .ok_or_else(|| AppError::NotFound("unknown server project".into()))?;
        let key: Option<String> = first.try_get("project_key")?;
        if first.try_get::<_, Option<i64>>("id")?.is_none() {
            rows.clear();
        }
        let has_more = rows.len() > limit;
        let items = rows
            .iter()
            .take(limit)
            .map(|r| summary(r, key.as_deref()))
            .collect::<Result<Vec<_>>>()?;
        let next_after = items.last().filter(|_| has_more).map(|t| {
            ListCursor {
                priority: t.priority,
                id: t.id,
            }
            .to_string()
        });
        Ok((
            key,
            CommandPayload::List {
                items,
                has_more,
                next_after,
            },
        ))
    }

    fn task_snapshot(
        &self,
        db: &mut postgres::Transaction<'_>,
        project: Uuid,
        request: ReadRequest,
    ) -> Result<(Option<String>, CommandPayload)> {
        let pid = project.to_string();
        let viewer = matches!(request, ReadRequest::ViewerTasks { .. });
        let meta = db
            .query_typed_opt(
                "SELECT project_key,
                 CASE WHEN $2 THEN (SELECT coalesce(max(event_id),0) FROM events WHERE project_id=$1) ELSE 0 END
                 FROM project JOIN projects USING(project_id) WHERE project_id=$1",
                &[(&pid, Type::TEXT), (&viewer, Type::BOOL)],
            )?
            .ok_or_else(|| AppError::NotFound("unknown server project".into()))?;
        let key: Option<String> = meta.try_get(0)?;
        let own = key.as_deref();
        let data = match request {
            ReadRequest::History {
                id,
                after,
                limit,
                event,
            } => {
                let task = Self::resolve_ref_pg(db, project, own, &id)?;
                super::history::task(db, &pid, own, task, after, limit, event)?
            }
            ReadRequest::ProjectHistory { after, limit } => {
                super::history::project(db, &pid, after, limit)?
            }
            ReadRequest::Search {
                text,
                ranked,
                prefix,
                label,
                after,
                offset,
                limit,
            } => super::search::Search {
                text,
                ranked,
                prefix,
                label,
                after,
                offset,
                limit,
            }
            .page(db, &pid, own)?,
            ReadRequest::Unlocks { offset, limit } => unlocks(db, &pid, own, offset, limit)?,
            ReadRequest::Attachments {
                id,
                all,
                after,
                limit,
            } => {
                let task = Self::resolve_ref_pg(db, project, own, &id)?;
                attachment_page(db, &pid, own, task, all, after.unwrap_or(0), limit)?
            }
            ReadRequest::Show { ids, rules } => {
                if ids.len() > MAX_SHOW_IDS {
                    return Err(AppError::validation(format!(
                        "show received {} task IDs; the limit is {MAX_SHOW_IDS}. Split the request.",
                        ids.len()
                    )));
                }
                let mut unique = Vec::with_capacity(ids.len());
                for raw in ids {
                    let id = integer(Self::resolve_ref_pg(db, project, own, &raw)?)?;
                    if !unique.contains(&id) {
                        unique.push(id);
                    }
                }
                show(db, &pid, own, &unique, rules, false)?
            }
            ReadRequest::ViewerShow { id } => {
                let task = Self::resolve_ref_pg(db, project, own, &id)?;
                show(db, &pid, own, &[integer(task)?], true, true)?
            }
            ReadRequest::ViewerTasks { request } => {
                let query = viewer::task_request(request)?;
                let page = viewer_page(
                    db,
                    &pid,
                    own,
                    &self.snapshot_epoch(),
                    meta.try_get(1)?,
                    query,
                )?;
                CommandPayload::ViewerTasks(page)
            }
            _ => return Err(bad("invalid project read dispatch")),
        };
        Ok((key, data))
    }
}

fn unlocks(
    db: &mut postgres::Transaction<'_>,
    pid: &str,
    key: Option<&str>,
    offset: u64,
    limit: usize,
) -> Result<CommandPayload> {
    let limit = validate_limit(limit)?;
    let sql = format!(
        "WITH unsat AS (
        SELECT d.task_id, count(*) AS missing FROM dependencies d
        JOIN tasks p ON (p.project_id,p.id)=(d.project_id,d.depends_on_id)
        WHERE d.project_id=$1 AND p.status NOT IN ('done','to-verify') GROUP BY d.task_id
    ), totals AS (
        SELECT d.depends_on_id AS id, count(*) AS direct,
          count(*) FILTER(WHERE child.status IN ('todo','in-progress') AND u.missing=1
           AND NOT EXISTS(SELECT FROM task_labels h WHERE h.project_id=$1 AND h.task_id=d.task_id AND h.label='needs-human')) AS ready
        FROM dependencies d JOIN tasks child ON (child.project_id,child.id)=(d.project_id,d.task_id)
        JOIN unsat u ON u.task_id=d.task_id
        WHERE d.project_id=$1 AND child.status NOT IN ('done','cancelled') GROUP BY d.depends_on_id
    )
    SELECT {SUMMARY}, x.direct,x.ready FROM totals x JOIN tasks t ON t.id=x.id AND t.project_id=$1
    WHERE t.status NOT IN ('done','cancelled','to-verify')
    ORDER BY x.ready DESC,x.direct DESC,t.priority,t.id LIMIT $2 OFFSET $3"
    );
    let rows = db.query_typed(
        &sql,
        &[
            (&pid, Type::TEXT),
            (&((limit + 1) as i64), Type::INT8),
            (&integer(offset)?, Type::INT8),
        ],
    )?;
    let has_more = rows.len() > limit;
    let items = rows
        .iter()
        .take(limit)
        .map(|row| {
            Ok(UnlockSummary {
                task: summary(row, key)?,
                direct_open_dependents: row.try_get::<_, i64>("direct")? as u64,
                immediately_runnable: row.try_get::<_, i64>("ready")? as u64,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(CommandPayload::Unlocks {
        items,
        has_more,
        next_offset: has_more.then_some(offset + limit as u64),
    })
}

pub(super) fn attachment_page(
    db: &mut impl GenericClient,
    pid: &str,
    key: Option<&str>,
    task: u64,
    all: bool,
    after: u64,
    limit: usize,
) -> Result<CommandPayload> {
    if !(1..=100).contains(&limit) {
        return Err(AppError::validation("attachment page limit must be 1-100"));
    }
    let rows = db.query_typed(
        "SELECT t.version,a.attachment_id,a.name,a.kind,a.media_type,b.original_size,b.stored_size,b.content_sha256,a.added_ms,a.detached_ms
         FROM tasks t LEFT JOIN task_attachments a ON a.project_id=t.project_id AND a.task_id=t.id
         AND a.attachment_id>$3 AND ($4 OR a.detached_event_id IS NULL)
         LEFT JOIN attachment_blobs b ON (b.project_id,b.blob_id)=(a.project_id,a.blob_id)
         WHERE t.project_id=$1 AND t.id=$2 ORDER BY a.attachment_id LIMIT $5",
        &[(&pid,Type::TEXT),(&integer(task)?,Type::INT8),(&integer(after)?,Type::INT8),(&all,Type::BOOL),(&((limit+1) as i64),Type::INT8)],
    )?;
    let version = rows
        .first()
        .ok_or_else(|| AppError::NotFound(format!("task {task}")))?
        .try_get::<_, i64>(0)? as u64;
    let has_more = rows.len() > limit;
    let mut items = Vec::new();
    for row in rows.iter().take(limit) {
        let Some(id) = row.try_get::<_, Option<i64>>(1)? else {
            continue;
        };
        items.push(AttachmentRecord {
            attachment: AttachmentSummary {
                id: id as u64,
                display_id: format!("A{id}"),
                name: row.try_get(2)?,
                kind: row.try_get(3)?,
                media_type: row.try_get(4)?,
                original_size: row.try_get::<_, i64>(5)? as u64,
                stored_size: row.try_get::<_, i64>(6)? as u64,
                sha256: row.try_get(7)?,
                added_ms: row.try_get(8)?,
            },
            detached_ms: row.try_get(9)?,
        });
    }
    let next_after = items
        .last()
        .filter(|_| has_more)
        .map(|i| i.attachment.display_id.clone());
    Ok(CommandPayload::AttachmentList {
        id: task,
        display_id: render_keyed_task_id(key, task),
        version,
        items,
        has_more,
        next_after,
    })
}

pub(super) fn utf8(bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes).map_err(|_| bad("stored Markdown is not UTF-8"))
}

pub(super) const ACTIVE_ATTACHMENTS: &str = "
    COALESCE((SELECT json_agg(json_build_object(
        'id',a.attachment_id,'display_id','A'||a.attachment_id,'name',a.name,
        'kind',a.kind,'media_type',a.media_type,'original_size',b.original_size,
        'stored_size',b.stored_size,'sha256',b.content_sha256,'added_ms',a.added_ms)
        ORDER BY a.attachment_id)
        FROM task_attachments a JOIN attachment_blobs b USING(project_id,blob_id)
        WHERE a.project_id=t.project_id AND a.task_id=t.id AND a.detached_event_id IS NULL
    )::text,'[]') AS retained";

/// Read only lengths before requesting bodies or graph details. Two bounded
/// statements regardless of the number of tasks, with no attachment envelopes.
pub(super) fn details(
    db: &mut impl GenericClient,
    pid: &str,
    key: Option<&str>,
    ids: &[i64],
    rules: bool,
    viewer: bool,
    budget: i64,
) -> Result<Details> {
    let meta = db.query_typed_one(
        "SELECT rules_version,CASE WHEN $3 THEN rules_markdown END,
          CASE WHEN $3 THEN octet_length(rules_markdown) ELSE 0 END
          + (SELECT coalesce(sum(octet_length(title)+octet_length(body)+CASE WHEN $4 THEN 0 ELSE 256 END),0)
             FROM tasks WHERE project_id=$1 AND id=ANY($2))
          + (SELECT coalesce(sum(octet_length(p.title)+CASE WHEN $4 THEN 0 ELSE 128 END),0)
             FROM dependencies d JOIN tasks p ON (p.project_id,p.id)=(d.project_id,d.depends_on_id)
             WHERE d.project_id=$1 AND d.task_id=ANY($2))
          + (SELECT coalesce(sum(octet_length(label)+CASE WHEN $4 THEN 0 ELSE 32 END),0)
             FROM task_labels WHERE project_id=$1 AND task_id=ANY($2))
          + CASE WHEN $4 THEN 0 ELSE (SELECT coalesce(sum(octet_length(name)+octet_length(media_type)+512),0)
             FROM task_attachments WHERE project_id=$1 AND task_id=ANY($2) AND detached_event_id IS NULL) END
         FROM project WHERE project_id=$1",
        &[(&pid,Type::TEXT),(&ids,Type::INT8_ARRAY),(&rules,Type::BOOL),(&viewer,Type::BOOL)],
    )?;
    if meta.try_get::<_, i64>(2)? > budget {
        return Err(AppError::ResponseLimit(if viewer {
            "viewer show source text exceeds 4 MiB; reduce the task text or rules"
        } else {
            "show contains too much text for one response. Split the request into fewer task IDs; read shared rules separately if needed"
        }.into()));
    }
    let sql = format!(
        r#"SELECT w.id,t.title,t.status,t.priority,t.version,t.created_ms,t.updated_ms,t.body,
         ARRAY(SELECT l.label FROM task_labels l WHERE l.project_id=t.project_id AND l.task_id=t.id ORDER BY l.label COLLATE "C"),
         COALESCE((SELECT json_agg(json_build_object('id',p.id,'status',p.status,'title',p.title,'version',p.version) ORDER BY p.id)
          FROM dependencies d JOIN tasks p ON (p.project_id,p.id)=(d.project_id,d.depends_on_id)
          WHERE d.project_id=t.project_id AND d.task_id=t.id)::text,'[]'),
         {ACTIVE_ATTACHMENTS},
         EXISTS(SELECT FROM dependencies c WHERE c.project_id=t.project_id AND c.depends_on_id=t.id)
         FROM unnest($2::bigint[]) WITH ORDINALITY AS w(id,ord)
         LEFT JOIN tasks t ON t.project_id=$1 AND t.id=w.id ORDER BY w.ord"#
    );
    let rows = db.query_typed(&sql, &[(&pid, Type::TEXT), (&ids, Type::INT8_ARRAY)])?;
    let mut missing = Vec::new();
    let mut items = Vec::with_capacity(rows.len());
    for r in rows {
        let id = r.try_get::<_, i64>(0)? as u64;
        let display_id = render_keyed_task_id(key, id);
        let Some(title) = r.try_get::<_, Option<String>>(1)? else {
            missing.push(display_id);
            continue;
        };
        let mut deps: Vec<DependencySummary> = serde_json::from_str(r.try_get(9)?)?;
        for dep in &mut deps {
            dep.display_id = render_keyed_task_id(key, dep.id);
        }
        let task = ShowTask {
            id,
            display_id,
            title,
            status: TaskStatus::from_row(r.try_get(2)?)
                .ok_or_else(|| bad("invalid stored status"))?,
            priority: r
                .try_get::<_, &str>(3)?
                .parse()
                .map_err(|_| bad("invalid stored priority"))?,
            version: r.try_get::<_, i64>(4)? as u64,
            body: utf8(r.try_get(7)?)?,
            labels: r.try_get(8)?,
            dependency_summaries: deps,
            attachments: serde_json::from_str(r.try_get(10)?)?,
        };
        items.push(Detail {
            task,
            created_ms: r.try_get(5)?,
            updated_ms: r.try_get(6)?,
            has_dependents: r.try_get(11)?,
        });
    }
    if !missing.is_empty() {
        let noun = if missing.len() == 1 { "task" } else { "tasks" };
        return Err(AppError::NotFound(format!(
            "{noun} {} not found in project {pid}; run tasks list to see the IDs in this project",
            missing.join(", ")
        )));
    }
    Ok(Details {
        items,
        rule_version: rules.then_some(meta.try_get::<_, i64>(0)? as u64),
        rules: meta
            .try_get::<_, Option<Vec<u8>>>(1)?
            .map(utf8)
            .transpose()?,
    })
}

pub(super) struct Details {
    items: Vec<Detail>,
    rule_version: Option<u64>,
    rules: Option<String>,
}
struct Detail {
    task: ShowTask,
    created_ms: i64,
    updated_ms: i64,
    has_dependents: bool,
}

impl Details {
    pub(super) fn viewer(mut self, key: Option<&str>) -> Result<(ViewerShowPayload, bool)> {
        let Detail {
            task,
            created_ms,
            updated_ms,
            has_dependents,
        } = self
            .items
            .pop()
            .ok_or_else(|| bad("missing viewer detail"))?;
        let detail = TaskDetail {
            attachments: task.attachments,
            priority: task.priority,
            id: task.id,
            display_id: task.display_id,
            status: task.status,
            version: task.version,
            title: task.title,
            body: task.body,
            deps: task.dependency_summaries.iter().map(|d| d.id).collect(),
            labels: task.labels,
            dependency_summaries: task.dependency_summaries,
            rule_version: self
                .rule_version
                .ok_or_else(|| bad("missing rule version"))?,
            rules: self.rules.ok_or_else(|| bad("missing project rules"))?,
        };
        Ok((
            ViewerShowPayload {
                protocol_version: viewer::PROTOCOL_VERSION,
                project_key: key.map(str::to_owned),
                task: detail,
                created_ms,
                updated_ms,
            },
            has_dependents,
        ))
    }
}
fn show(
    db: &mut postgres::Transaction<'_>,
    pid: &str,
    key: Option<&str>,
    ids: &[i64],
    include_rules: bool,
    viewer: bool,
) -> Result<CommandPayload> {
    let details = details(db, pid, key, ids, include_rules, viewer, 4 * 1024 * 1024)?;
    if viewer {
        return Ok(CommandPayload::ViewerShow(details.viewer(key)?.0));
    }
    let Details {
        mut items,
        rule_version,
        rules,
    } = details;
    if items.len() == 1 {
        Ok(CommandPayload::Show(ShowPayload {
            task: items.remove(0).task,
            rule_version,
            rules,
        }))
    } else {
        Ok(CommandPayload::ShowMany {
            items: items.into_iter().map(|i| i.task).collect(),
            rule_version,
            rules,
        })
    }
}

fn viewer_page(
    db: &mut postgres::Transaction<'_>,
    pid: &str,
    key: Option<&str>,
    epoch: &str,
    event: i64,
    q: TaskQuery,
) -> Result<ViewerTasksPayload> {
    // A project-key change can change the meaning of a keyed filter even
    // without a task event. Bind that identity as well as the process epoch.
    let identity = format!("{epoch}:{}", key.unwrap_or(""));
    let count = q
        .snapshot
        .as_deref()
        .map(|token| viewer::validate_task_token(token, pid, &identity, event, &q))
        .transpose()?
        .map(integer)
        .transpose()?;
    let task_id = parse_ledger_task_id(&q.query, key)
        .ok()
        .map(integer)
        .transpose()?;
    let needle = q.query.to_ascii_lowercase().into_bytes();
    let statuses = q
        .statuses
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let priorities = q
        .priorities
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let readiness = match q.readiness {
        Readiness::Any => "true",
        Readiness::Runnable => RUNNABLE,
        Readiness::Waiting => "t.status NOT IN ('done','cancelled') AND EXISTS(
          SELECT FROM dependencies d JOIN tasks p ON (p.project_id,p.id)=(d.project_id,d.depends_on_id)
          WHERE d.project_id=t.project_id AND d.task_id=t.id AND p.status<>'done')",
    };
    let dir = match q.direction {
        Direction::Asc => "ASC",
        Direction::Desc => "DESC",
    };
    let order = match q.sort {
        TaskSort::Id => format!("t.id {dir}"),
        TaskSort::Priority => format!("t.priority {dir},t.id"),
        TaskSort::Status => format!("CASE t.status WHEN 'draft' THEN 0 WHEN 'todo' THEN 1 WHEN 'in-progress' THEN 2
             WHEN 'to-verify' THEN 3 WHEN 'blocked' THEN 4 WHEN 'done' THEN 5 WHEN 'cancelled' THEN 6 ELSE 7 END {dir},t.id"),
        TaskSort::Title => format!(r#"lower(t.title COLLATE "C") {dir},t.title COLLATE "C" {dir},t.id"#),
        TaskSort::Created => format!("t.created_ms {dir},t.id"),
        TaskSort::Updated => format!("t.updated_ms {dir},t.id"),
    };
    // A one-row count keeps an empty offset page distinguishable from an
    // empty project. Later pages reuse the count carried in the validated token.
    // A literal filter can visit every body. Compute that set once for the
    // count and the first page, retaining only IDs. Other pages can use a
    // sorted index and stop at the limit without spooling the whole project.
    const COLUMNS: &str =
        "t.project_id,t.id,t.title,t.status,t.priority,t.version,t.created_ms,t.updated_ms";
    // Rank only on an explicit lookup. Spool IDs and ordinals, never bodies.
    // The rank, count and bounded page share one evaluation of every filter.
    let (materialize, fields, page) = if q.locate_id.is_some() {
        let total = if count.is_some() { "$10" } else { "count(*)" };
        (
            "MATERIALIZED",
            format!("t.id, row_number() OVER (ORDER BY {order}) - 1 AS pos"),
            format!(
                "stats AS (SELECT {total} AS total, max(pos) FILTER (WHERE id=$11) AS idx FROM filtered),
                 bounds AS (SELECT total, idx, coalesce(idx,least($9,greatest(0,total-1))) / $8 * $8 AS off FROM stats),
                 page AS (SELECT {COLUMNS} FROM
                    (SELECT id FROM filtered WHERE pos >= (SELECT off FROM bounds)
                       AND pos < (SELECT off FROM bounds) + $8 LIMIT $8) f
                    JOIN tasks t ON t.project_id=$1 AND t.id=f.id)"
            ),
        )
    } else {
        let (materialize, fields, source) =
            if count.is_none() && !needle.is_empty() && task_id.is_none() {
                (
                    "MATERIALIZED",
                    "t.id",
                    "filtered f JOIN tasks t ON t.project_id=$1 AND t.id=f.id",
                )
            } else {
                ("NOT MATERIALIZED", COLUMNS, "filtered t")
            };
        (materialize, fields.to_owned(), format!(
            "bounds AS (SELECT coalesce($10,(SELECT count(*) FROM filtered)) AS total, $11 AS idx, $9 AS off),
             page AS (SELECT {COLUMNS} FROM {source} ORDER BY {order} LIMIT $8 OFFSET $9)"
        ))
    };
    let sql = format!(
        r#"WITH filtered AS {materialize} (
        SELECT {fields}
        FROM tasks t WHERE t.project_id=$1
           AND (NOT $6 OR t.status NOT IN ('done','cancelled'))
           AND (cardinality($4)=0 OR t.status=ANY($4))
           AND (cardinality($5)=0 OR t.priority=ANY($5))
           AND NOT EXISTS(SELECT FROM unnest($7) f(label) WHERE NOT EXISTS(
             SELECT FROM task_labels l WHERE l.project_id=t.project_id AND l.task_id=t.id AND l.label=f.label))
           AND ({readiness})
           AND (octet_length($2)=0 OR CASE WHEN $3 IS NOT NULL THEN t.id=$3 ELSE {literal} END)
        ), {page}
        SELECT c.total, c.idx, c.off, t.*,
           ARRAY(SELECT l.label FROM task_labels l WHERE l.project_id=t.project_id AND l.task_id=t.id ORDER BY l.label COLLATE "C") AS labels,
           (SELECT count(*) FROM task_attachments a WHERE a.project_id=t.project_id AND a.task_id=t.id AND a.detached_event_id IS NULL) AS attachments,
           deps.*
        FROM bounds c
        LEFT JOIN page t ON true
        LEFT JOIN LATERAL (
          SELECT count(*) AS dependency_count,
            count(*) FILTER(WHERE t.status NOT IN ('done','cancelled') AND p.status <> 'done') AS waiting,
            count(*) FILTER(WHERE t.status NOT IN ('done','cancelled') AND p.status = 'to-verify') AS verifying
          FROM dependencies d JOIN tasks p ON (p.project_id,p.id)=(d.project_id,d.depends_on_id)
          WHERE d.project_id=t.project_id AND d.task_id=t.id
        ) deps ON true ORDER BY {order}"#,
        literal = substring(&needle),
    );
    let rows = db.query_typed(
        &sql,
        &[
            (&pid, Type::TEXT),
            (&needle, Type::BYTEA),
            (&task_id, Type::INT8),
            (&statuses, Type::TEXT_ARRAY),
            (&priorities, Type::TEXT_ARRAY),
            (&(q.scope == Scope::Open), Type::BOOL),
            (&q.labels, Type::TEXT_ARRAY),
            (&integer(q.limit)?, Type::INT8),
            (&integer(q.offset)?, Type::INT8),
            (&count, Type::INT8),
            (&q.locate_id.map(integer).transpose()?, Type::INT8),
        ],
    )?;
    let meta = rows
        .first()
        .ok_or_else(|| bad("viewer result missing count"))?;
    let total_count = meta.try_get::<_, i64>("total")? as u64;
    let offset = meta.try_get::<_, i64>("off")? as u64;
    let index = meta.try_get::<_, Option<i64>>("idx")?.map(|i| i as u64);
    let location = q
        .locate_id
        .map(|id| viewer::SelectionLocation { id, index });
    let snapshot = viewer::tasks_token(pid, &identity, event, total_count, &q);
    let mut items = Vec::with_capacity(rows.len());
    let mut bytes = 0;
    for row in rows {
        let Some(id) = row.try_get::<_, Option<i64>>("id")? else {
            continue;
        };
        let id = id as u64;
        let title: String = row.try_get("title")?;
        let labels: Vec<String> = row.try_get("labels")?;
        bytes += title.len() + labels.iter().map(String::len).sum::<usize>();
        if bytes > 4 * 1024 * 1024 {
            return Err(AppError::ResponseLimit(
                "viewer task page source text exceeds 4 MiB; request a smaller page".into(),
            ));
        }
        items.push(TaskItem {
            id,
            display_id: render_keyed_task_id(key, id),
            title,
            labels,
            status: TaskStatus::from_row(row.try_get("status")?)
                .ok_or_else(|| bad("invalid stored status"))?,
            priority: row
                .try_get::<_, &str>("priority")?
                .parse()
                .map_err(|_| bad("invalid stored priority"))?,
            version: row.try_get::<_, i64>("version")? as u64,
            attachment_count: row.try_get::<_, i64>("attachments")? as u64,
            dependency_count: row.try_get::<_, i64>("dependency_count")? as u64,
            waiting_dependency_count: row.try_get::<_, i64>("waiting")? as u64,
            verifying_dependency_count: row.try_get::<_, i64>("verifying")? as u64,
            created_ms: row.try_get("created_ms")?,
            updated_ms: row.try_get("updated_ms")?,
        });
    }
    let end = offset + items.len() as u64;
    Ok(ViewerTasksPayload {
        protocol_version: viewer::PROTOCOL_VERSION,
        location,
        project_key: key.map(str::to_owned),
        items,
        total_count,
        offset,
        limit: q.limit,
        has_more: end < total_count,
        next_offset: (end < total_count).then_some(end),
        snapshot,
    })
}
