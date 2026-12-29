//! Read a single snapshot of history without collecting a page of task bodies.
use super::{reads::integer, validation::validate_limit, Result};
use crate::{
    model::{render_keyed_task_id, HistoryEvent, MetadataEvent},
    output::CommandPayload,
    AppError,
};
use postgres::{
    fallible_iterator::FallibleIterator,
    types::{ToSql, Type},
    Transaction,
};
use serde_json::Value;

pub(super) fn task(
    db: &mut Transaction<'_>,
    pid: &str,
    key: Option<&str>,
    id: u64,
    after: Option<u64>,
    limit: usize,
    event: Option<u64>,
) -> Result<CommandPayload> {
    let display_id = render_keyed_task_id(key, id);
    let task = integer(id)?;
    let selected = event.map(integer).transpose()?;
    let (cursor, limit) = match selected {
        Some(n) => (n.saturating_sub(1), 1),
        None => (integer(after.unwrap_or(0))?, validate_limit(limit)?),
    };
    // Only the preceding task event may be outside the page. Lag the
    // original text references, never a sorted set of expanded jsonb values.
    // Materialize the comparison once to avoid re-parsing each body for
    // every output column. Fallback pairs are consumed one row at a time.
    let sql = "WITH page AS (
         SELECT event_id,operation,resulting_version,created_ms,snapshot_json,attribution_json
         FROM events WHERE project_id=$1 AND task_id=$2 AND entity_type='task'
           AND event_id>$3 AND ($4 IS NULL OR event_id=$4) ORDER BY event_id LIMIT $5
       ), pairs AS (
         SELECT page.*, lag(snapshot_json,1,(
           SELECT snapshot_json FROM events
           WHERE project_id=$1 AND task_id=$2 AND entity_type='task' AND event_id<=$3
           ORDER BY event_id DESC LIMIT 1
         )) OVER (ORDER BY event_id) AS prior FROM page
       ), compared AS MATERIALIZED (
         SELECT pairs.*, task_history_changes(prior,snapshot_json) AS fields FROM pairs
       )
       SELECT event_id, operation, resulting_version, created_ms, attribution_json, fields,
              CASE WHEN fields IS NULL THEN prior END,
              CASE WHEN $4 IS NOT NULL OR (fields IS NULL AND prior IS NOT NULL)
                   THEN snapshot_json END
       FROM compared ORDER BY event_id";
    let fetch = (limit + 1) as i64;
    let params: [(&(dyn ToSql + Sync), Type); 5] = [
        (&pid, Type::TEXT),
        (&task, Type::INT8),
        (&cursor, Type::INT8),
        (&selected, Type::INT8),
        (&fetch, Type::INT8),
    ];
    let mut rows = db.query_typed_raw(sql, params)?;
    let mut items = Vec::with_capacity(limit);
    let mut has_more = false;
    while let Some(row) = rows.next()? {
        if items.len() == limit {
            has_more = true;
            break;
        }
        let text: Option<&str> = row.try_get(7)?;
        let mut changed_fields: Option<Vec<String>> = row.try_get(5)?;
        if let Some(previous) = row.try_get::<_, Option<&str>>(6)? {
            changed_fields = changes(
                previous,
                text.ok_or_else(|| super::bad("missing history snapshot"))?,
            );
        }
        items.push(HistoryEvent {
            event_id: row.try_get::<_, i64>(0)? as u64,
            task_id: Some(id),
            entity_type: "task".into(),
            operation: row.try_get(1)?,
            resulting_version: row.try_get(2)?,
            created_ms: row.try_get(3)?,
            attribution: row
                .try_get::<_, Option<&str>>(4)?
                .map(serde_json::from_str)
                .transpose()?,
            changed_fields,
            snapshot_json: text.filter(|_| event.is_some()).map(str::to_owned),
        });
    }
    if let Some(n) = event {
        if items.is_empty() {
            return Err(AppError::NotFound(format!(
                "event {n} not found for task {display_id} in project {pid}; run tasks history --project {pid} to list events"
            )));
        }
    }
    let next_after = items.last().filter(|_| event.is_none()).map(|r| r.event_id);
    Ok(CommandPayload::History {
        id,
        display_id,
        items,
        has_more,
        next_after,
    })
}

fn changes(previous: &str, current: &str) -> Option<Vec<String>> {
    let Value::Object(previous) = serde_json::from_str(previous).ok()? else {
        return None;
    };
    let Value::Object(current) = serde_json::from_str(current).ok()? else {
        return None;
    };
    let mut fields = Vec::new();
    for field in [
        "title",
        "body",
        "status",
        "priority",
        "labels",
        "deps",
        "attachments",
    ] {
        if let (Some(cv), Some(pv)) = (current.get(field), previous.get(field)) {
            if !cv.is_null() && !pv.is_null() && cv != pv {
                fields.push(field.to_owned());
            }
        }
    }
    Some(fields)
}

pub(super) fn project(
    db: &mut Transaction<'_>,
    pid: &str,
    after: Option<u64>,
    limit: usize,
) -> Result<CommandPayload> {
    let limit = validate_limit(limit)?;
    let after = integer(after.unwrap_or(0))?;
    let bytes: i64 = db
        .query_typed_one(
            "SELECT coalesce(sum(octet_length(snapshot_json)+octet_length(attribution_json)+256),0)
         FROM (SELECT snapshot_json,attribution_json FROM metadata_events
           WHERE project_id=$1 AND event_id>$2 ORDER BY event_id LIMIT $3) page",
            &[
                (&pid, Type::TEXT),
                (&after, Type::INT8),
                (&(limit as i64), Type::INT8),
            ],
        )?
        .try_get(0)?;
    if bytes > 4 * 1024 * 1024 {
        return Err(AppError::ResponseLimit(
            "project history exceeds the response budget; request a smaller page".into(),
        ));
    }
    let rows = db.query_typed(
        "SELECT event_id,operation,created_ms,snapshot_json,attribution_json
         FROM metadata_events WHERE project_id=$1 AND event_id>$2 ORDER BY event_id LIMIT $3",
        &[
            (&pid, Type::TEXT),
            (&after, Type::INT8),
            (&((limit + 1) as i64), Type::INT8),
        ],
    )?;
    let has_more = rows.len() > limit;
    let mut items = Vec::with_capacity(limit);
    for row in rows.iter().take(limit) {
        let snapshot: &str = row.try_get(3)?;
        let attribution: &str = row.try_get(4)?;
        items.push(MetadataEvent {
            event_id: row.try_get::<_, i64>(0)? as u64,
            operation: row.try_get(1)?,
            created_ms: row.try_get(2)?,
            snapshot: serde_json::from_str(snapshot)?,
            attribution: serde_json::from_str(attribution)?,
        });
    }
    let next_after = items.last().filter(|_| has_more).map(|r| r.event_id);
    Ok(CommandPayload::ProjectHistory {
        items,
        has_more,
        next_after,
    })
}
