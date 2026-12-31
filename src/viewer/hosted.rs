//! PostgreSQL viewer request validation, catalogue sorting and snapshot tokens.
use super::*;
use crate::{labels, model::TaskUpdate};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;
fn request_object(value: Value) -> Result<Map<String, Value>, AppError> {
    match value {
        Value::Object(map) => Ok(map),
        other => Err(AppError::Usage(format!(
            "the viewer request must be a JSON object, found {}",
            json_kind(&other)
        ))),
    }
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn reject_unknown_keys(map: &Map<String, Value>, allowed: &[&str]) -> Result<(), AppError> {
    if let Some(key) = map.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(AppError::Usage(format!(
            "unknown viewer request field '{key}'; supported fields are {}",
            allowed.join(", ")
        )));
    }
    Ok(())
}

fn field_type_error(field: &str, expected: &str, value: &Value) -> AppError {
    AppError::Usage(format!(
        "'{field}' must be {expected}, found {}",
        json_kind(value)
    ))
}

fn field_null_error(field: &str) -> AppError {
    AppError::Usage(format!(
        "'{field}' must not be null; omit the field to keep the documented default"
    ))
}

fn unsupported_value(field: &str, value: &str, allowed: &[&str]) -> AppError {
    AppError::Usage(format!(
        "'{field}' has the unsupported value '{value}'; supported values are {}",
        allowed.join(", ")
    ))
}

fn optional_string(map: &Map<String, Value>, field: &str) -> Result<Option<String>, AppError> {
    match map.get(field) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(Value::Null) => Err(field_null_error(field)),
        Some(other) => Err(field_type_error(field, "a string", other)),
    }
}

/// `snapshot` is the one optional field where an explicit null is documented.
fn nullable_string(map: &Map<String, Value>, field: &str) -> Result<Option<String>, AppError> {
    match map.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(other) => Err(field_type_error(field, "a string or null", other)),
    }
}

fn optional_string_array(
    map: &Map<String, Value>,
    field: &str,
) -> Result<Option<Vec<String>>, AppError> {
    match map.get(field) {
        None => Ok(None),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(text) => out.push(text.clone()),
                    other => return Err(field_type_error(field, "an array of strings", other)),
                }
            }
            Ok(Some(out))
        }
        Some(Value::Null) => Err(field_null_error(field)),
        Some(other) => Err(field_type_error(field, "an array of strings", other)),
    }
}

fn optional_u64_array(map: &Map<String, Value>, field: &str) -> Result<Option<Vec<u64>>, AppError> {
    match map.get(field) {
        None => Ok(None),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::Number(number) => match number.as_u64() {
                        Some(value) => out.push(value),
                        None => {
                            return Err(AppError::Usage(format!(
                                "'{field}' items must be whole numbers that are zero or greater"
                            )))
                        }
                    },
                    other => {
                        return Err(field_type_error(field, "an array of whole numbers", other))
                    }
                }
            }
            Ok(Some(out))
        }
        Some(Value::Null) => Err(field_null_error(field)),
        Some(other) => Err(field_type_error(field, "an array of whole numbers", other)),
    }
}

fn optional_u64(map: &Map<String, Value>, field: &str) -> Result<Option<u64>, AppError> {
    match map.get(field) {
        None => Ok(None),
        Some(Value::Number(number)) => match number.as_u64() {
            Some(value) => Ok(Some(value)),
            None => Err(AppError::Usage(format!(
                "'{field}' must be a whole number that is zero or greater"
            ))),
        },
        Some(Value::Null) => Err(field_null_error(field)),
        Some(other) => Err(field_type_error(field, "a whole number", other)),
    }
}

fn required_positive_u64(map: &Map<String, Value>, field: &str) -> Result<u64, AppError> {
    let value = map.get(field).ok_or_else(|| {
        AppError::Usage(format!(
            "the viewer request is missing the required field '{field}'"
        ))
    })?;
    match value {
        Value::Number(number) => match number.as_u64() {
            Some(value) if value > 0 => Ok(value),
            _ => Err(AppError::Usage(format!(
                "'{field}' must be a positive whole number"
            ))),
        },
        other => Err(field_type_error(field, "a positive whole number", other)),
    }
}

fn enum_field<T>(
    map: &Map<String, Value>,
    field: &str,
    allowed: &[&str],
    default: T,
    parse: fn(&str) -> Option<T>,
) -> Result<T, AppError> {
    match map.get(field) {
        None => Ok(default),
        Some(Value::String(text)) => {
            parse(text).ok_or_else(|| unsupported_value(field, text, allowed))
        }
        Some(Value::Null) => Err(field_null_error(field)),
        Some(other) => Err(field_type_error(field, "a string", other)),
    }
}

fn optional_enum_field<T>(
    map: &Map<String, Value>,
    field: &str,
    allowed: &[&str],
    parse: fn(&str) -> Option<T>,
) -> Result<Option<T>, AppError> {
    match map.get(field) {
        None => Ok(None),
        Some(Value::String(text)) => parse(text)
            .map(Some)
            .ok_or_else(|| unsupported_value(field, text, allowed)),
        Some(Value::Null) => Err(field_null_error(field)),
        Some(other) => Err(field_type_error(field, "a string", other)),
    }
}

fn enum_array_field<T>(
    map: &Map<String, Value>,
    field: &str,
    allowed: &[&str],
    parse: fn(&str) -> Option<T>,
) -> Result<Vec<T>, AppError> {
    match map.get(field) {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::String(text) => out
                        .push(parse(text).ok_or_else(|| unsupported_value(field, text, allowed))?),
                    other => return Err(field_type_error(field, "an array of strings", other)),
                }
            }
            Ok(out)
        }
        Some(Value::Null) => Err(field_null_error(field)),
        Some(other) => Err(field_type_error(field, "an array of strings", other)),
    }
}

fn parse_canonical_status(value: &str) -> Option<TaskStatus> {
    match value {
        "draft" => Some(TaskStatus::Backlog),
        "todo" => Some(TaskStatus::Ready),
        "in-progress" => Some(TaskStatus::InProgress),
        "to-verify" => Some(TaskStatus::ToVerify),
        "blocked" => Some(TaskStatus::Blocked),
        "done" => Some(TaskStatus::Done),
        "cancelled" => Some(TaskStatus::Cancelled),
        _ => None,
    }
}

fn parse_canonical_priority(value: &str) -> Option<Priority> {
    match value {
        "P0" => Some(Priority::P0),
        "P1" => Some(Priority::P1),
        "P2" => Some(Priority::P2),
        "P3" => Some(Priority::P3),
        _ => None,
    }
}

fn status_rank(status: &TaskStatus) -> u8 {
    match status {
        TaskStatus::Backlog => 0,
        TaskStatus::Ready => 1,
        TaskStatus::InProgress => 2,
        TaskStatus::ToVerify => 3,
        TaskStatus::Blocked => 4,
        TaskStatus::Done => 5,
        TaskStatus::Cancelled => 6,
    }
}

fn priority_rank(priority: Priority) -> u8 {
    match priority {
        Priority::P0 => 0,
        Priority::P1 => 1,
        Priority::P2 => 2,
        Priority::P3 => 3,
    }
}

fn page_limit(limit: u64) -> Result<u64, AppError> {
    if (1..=MAX_LIMIT).contains(&limit) {
        Ok(limit)
    } else {
        Err(AppError::Usage(format!(
            "'limit' must be between 1 and {MAX_LIMIT}; got {limit}"
        )))
    }
}

fn page_offset(offset: u64) -> Result<u64, AppError> {
    if offset > i64::MAX as u64 {
        return Err(AppError::Usage(format!(
            "'offset' must fit the signed 64-bit integer range; got {offset}"
        )));
    }
    Ok(offset)
}

fn compare_ascii_text(left: &str, right: &str) -> std::cmp::Ordering {
    left.to_ascii_lowercase()
        .cmp(&right.to_ascii_lowercase())
        .then_with(|| left.cmp(right))
}

fn contains_ascii_insensitive(haystack: &str, needle: &str) -> bool {
    haystack.to_ascii_lowercase().contains(needle)
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Snapshot tokens
// ---------------------------------------------------------------------------

fn encode_token(payload: &Value) -> String {
    let bytes = serde_json::to_vec(payload).unwrap_or_default();
    let mut token = String::with_capacity(SNAPSHOT_PREFIX.len() + bytes.len() * 2);
    token.push_str(SNAPSHOT_PREFIX);
    for byte in bytes {
        token.push_str(&format!("{byte:02x}"));
    }
    token
}

fn decode_token(token: &str) -> Option<Value> {
    let hex = token.strip_prefix(SNAPSHOT_PREFIX)?;
    if hex.len() % 2 != 0 {
        return None;
    }
    let raw = hex.as_bytes();
    let mut bytes = Vec::with_capacity(raw.len() / 2);
    let mut index = 0;
    while index < raw.len() {
        let pair = std::str::from_utf8(&raw[index..index + 2]).ok()?;
        bytes.push(u8::from_str_radix(pair, 16).ok()?);
        index += 2;
    }
    serde_json::from_slice(&bytes).ok()
}

fn stale_snapshot(reason: &str) -> AppError {
    AppError::StaleSnapshot(format!(
        "{reason}; reload the list from offset 0 and discard cached pages"
    ))
}

/// Compare a decoded token against the expected payload, ignoring the bound
/// count so a valid page can reuse it without recounting.
fn token_matches(decoded: &Value, expected: &Value) -> Option<u64> {
    let count = decoded.get("count")?.as_u64();
    let mut trimmed = decoded.clone();
    if let Value::Object(map) = &mut trimmed {
        map.remove("count");
    }
    (trimmed == *expected).then_some(count?)
}

// ---------------------------------------------------------------------------
// viewer projects
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectState {
    All,
    HasOpen,
    HasBlocked,
    Complete,
    Empty,
    Unavailable,
    Active,
    Archived,
}

impl ProjectState {
    const VALUES: [&'static str; 8] = [
        "all",
        "has-open",
        "has-blocked",
        "complete",
        "empty",
        "unavailable",
        "active",
        "archived",
    ];

    fn parse(value: &str) -> Option<Self> {
        match value {
            "all" => Some(Self::All),
            "has-open" => Some(Self::HasOpen),
            "has-blocked" => Some(Self::HasBlocked),
            "complete" => Some(Self::Complete),
            "empty" => Some(Self::Empty),
            "unavailable" => Some(Self::Unavailable),
            "active" => Some(Self::Active),
            "archived" => Some(Self::Archived),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::HasOpen => "has-open",
            Self::HasBlocked => "has-blocked",
            Self::Complete => "complete",
            Self::Empty => "empty",
            Self::Unavailable => "unavailable",
            Self::Active => "active",
            Self::Archived => "archived",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectSort {
    Name,
    Open,
    Total,
    Blocked,
    Started,
    LastWrite,
    Progress,
}

impl ProjectSort {
    const VALUES: [&'static str; 7] = [
        "name",
        "open",
        "total",
        "blocked",
        "started",
        "last-write",
        "progress",
    ];

    fn parse(value: &str) -> Option<Self> {
        match value {
            "name" => Some(Self::Name),
            "open" => Some(Self::Open),
            "total" => Some(Self::Total),
            "blocked" => Some(Self::Blocked),
            "started" => Some(Self::Started),
            "last-write" => Some(Self::LastWrite),
            "progress" => Some(Self::Progress),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Open => "open",
            Self::Total => "total",
            Self::Blocked => "blocked",
            Self::Started => "started",
            Self::LastWrite => "last-write",
            Self::Progress => "progress",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Asc,
    Desc,
}

impl Direction {
    const VALUES: [&'static str; 2] = ["asc", "desc"];

    fn parse(value: &str) -> Option<Self> {
        match value {
            "asc" => Some(Self::Asc),
            "desc" => Some(Self::Desc),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }

    fn descending(self) -> bool {
        matches!(self, Self::Desc)
    }
}

struct ProjectQuery {
    locate_id: Option<String>,
    query: String,
    state: ProjectState,
    sort: ProjectSort,
    direction: Direction,
    offset: u64,
    limit: u64,
    snapshot: Option<String>,
}

struct ProjectRecord {
    project_id: String,
    name: String,
    sampled_at_ms: i64,
    archived_at_ms: Option<i64>,
    stats: Option<ProjectStats>,
}

impl From<ProjectRecord> for ProjectItem {
    fn from(record: ProjectRecord) -> Self {
        Self {
            project_key: record
                .stats
                .as_ref()
                .and_then(|stats| stats.project_key.clone()),
            project_id: record.project_id,
            name: record.name,
            roots: Vec::new(),
            availability: "available",
            error: None,
            sampled_at_ms: record.sampled_at_ms,
            archived_at_ms: record.archived_at_ms,
            stats: record.stats,
        }
    }
}

fn project_request(value: Value) -> Result<ProjectQuery, AppError> {
    let map = request_object(value)?;
    reject_unknown_keys(
        &map,
        &[
            "query",
            "state",
            "locate_id",
            "sort",
            "direction",
            "offset",
            "limit",
            "snapshot",
        ],
    )?;
    Ok(ProjectQuery {
        locate_id: optional_string(&map, "locate_id")?
            .map(|id| {
                Uuid::parse_str(&id)
                    .map(|uuid| uuid.to_string())
                    .map_err(|_| AppError::Usage("'locate_id' must be a project UUID".into()))
            })
            .transpose()?,
        query: optional_string(&map, "query")?
            .unwrap_or_default()
            .trim()
            .to_string(),
        state: enum_field(
            &map,
            "state",
            &ProjectState::VALUES,
            ProjectState::All,
            ProjectState::parse,
        )?,
        sort: enum_field(
            &map,
            "sort",
            &ProjectSort::VALUES,
            ProjectSort::Name,
            ProjectSort::parse,
        )?,
        direction: enum_field(
            &map,
            "direction",
            &Direction::VALUES,
            Direction::Asc,
            Direction::parse,
        )?,
        offset: page_offset(optional_u64(&map, "offset")?.unwrap_or(0))?,
        limit: page_limit(optional_u64(&map, "limit")?.unwrap_or(DEFAULT_LIMIT))?,
        snapshot: nullable_string(&map, "snapshot")?,
    })
}

fn project_params(query: &ProjectQuery) -> Value {
    serde_json::json!({
        "query": query.query,
        "state": query.state.as_str(),
        "sort": query.sort.as_str(),
        "direction": query.direction.as_str(),
    })
}

fn projects_token(query: &ProjectQuery, catalog_digest: &str) -> String {
    encode_token(&serde_json::json!({
        "v": PROTOCOL_VERSION,
        "kind": "projects",
        "params": project_params(query),
        "catalog": catalog_digest,
    }))
}

fn validate_projects_token(
    token: &str,
    query: &ProjectQuery,
    catalog_digest: &str,
) -> Result<(), AppError> {
    let decoded = decode_token(token)
        .ok_or_else(|| stale_snapshot("the snapshot token is not a valid v1 token"))?;
    let expected = serde_json::json!({
        "v": PROTOCOL_VERSION,
        "kind": "projects",
        "params": project_params(query),
        "catalog": catalog_digest,
    });
    if decoded != expected {
        return Err(stale_snapshot(
            "the project catalog or query changed since this page was requested",
        ));
    }
    Ok(())
}

/// Server-owned catalog rows sampled directly from PostgreSQL in one query.
pub(crate) fn projects_from_pg_snapshots(
    request: Value,
    snapshots: Vec<(String, String, ProjectStats, Option<i64>)>,
    root_matches: &[Uuid],
) -> Result<ViewerProjectsPayload, AppError> {
    if snapshots.len() > 10_000 {
        return Err(AppError::ResponseLimit(
            "viewer catalog exceeds 10000 projects".into(),
        ));
    }
    let query = project_request(request)?;
    let sampled_at_ms = now_ms();
    let records = snapshots
        .into_iter()
        .map(|(project_id, name, stats, archived_at_ms)| ProjectRecord {
            project_id,
            name,
            sampled_at_ms,
            archived_at_ms,
            stats: Some(stats),
        })
        .collect();
    finish_server_projects(query, records, root_matches)
}

fn finish_server_projects(
    query: ProjectQuery,
    records: Vec<ProjectRecord>,
    root_matches: &[Uuid],
) -> Result<ViewerProjectsPayload, AppError> {
    let mut catalog_digest = catalog_hash(&records);
    let mut matched_ids = root_matches.iter().map(Uuid::to_string).collect::<Vec<_>>();
    matched_ids.sort();
    matched_ids.dedup();
    let mut hasher = Sha256::new();
    hasher.update(catalog_digest.as_bytes());
    for id in &matched_ids {
        hasher.update(id.as_bytes());
        hasher.update(b"\n");
    }
    catalog_digest = crate::format_hash(&hasher.finalize());
    if let Some(token) = query.snapshot.as_deref() {
        validate_projects_token(token, &query, &catalog_digest)?;
    }
    let mut filtered = records
        .into_iter()
        .filter(|record| {
            let root_match = matched_ids.binary_search(&record.project_id).is_ok();
            matches_project_query(record, &query, root_match)
        })
        .collect::<Vec<_>>();
    sort_projects(&mut filtered, &query);
    let total_count = filtered.len() as u64;
    let location = query.locate_id.as_ref().map(|id| SelectionLocation {
        id: id.clone(),
        index: filtered
            .iter()
            .position(|row| row.project_id == *id)
            .map(|i| i as u64),
    });
    let offset = location.as_ref().map_or(query.offset, |target| {
        target
            .index
            .unwrap_or(query.offset.min(total_count.saturating_sub(1)))
            / query.limit
            * query.limit
    });
    let items = filtered
        .into_iter()
        .skip(offset as usize)
        .take(query.limit as usize)
        .map(ProjectItem::from)
        .collect::<Vec<_>>();
    let has_more = offset.saturating_add(items.len() as u64) < total_count;
    let next_offset = has_more.then_some(offset + items.len() as u64);
    Ok(ViewerProjectsPayload {
        protocol_version: PROTOCOL_VERSION,
        location,
        items,
        total_count,
        offset,
        limit: query.limit,
        has_more,
        next_offset,
        snapshot: projects_token(&query, &catalog_digest),
    })
}

fn matches_project_query(record: &ProjectRecord, query: &ProjectQuery, root_match: bool) -> bool {
    if record.archived_at_ms.is_some() && query.state != ProjectState::Archived {
        return false;
    }
    if !root_match && !query.query.is_empty() {
        let alternatives = query.query.to_ascii_lowercase();
        let key = record
            .stats
            .as_ref()
            .and_then(|stats| stats.project_key.as_deref());
        let matched = std::iter::once(record.name.as_str())
            .chain(std::iter::once(record.project_id.as_str()))
            .chain(key)
            .any(|haystack| {
                alternatives
                    .split('|')
                    .map(str::trim)
                    .filter(|needle| !needle.is_empty())
                    .any(|needle| contains_ascii_insensitive(haystack, needle))
            });
        if !matched {
            return false;
        }
    }
    let stats = record.stats.as_ref();
    match query.state {
        ProjectState::All => true,
        ProjectState::Active => record.archived_at_ms.is_none(),
        ProjectState::Archived => record.archived_at_ms.is_some(),
        ProjectState::Unavailable => false,
        ProjectState::HasOpen => stats.is_some_and(|stats| stats.open > 0),
        ProjectState::HasBlocked => stats.is_some_and(|stats| stats.blocked > 0),
        ProjectState::Complete => {
            stats.is_some_and(|stats| stats.total > stats.cancelled && stats.open == 0)
        }
        ProjectState::Empty => stats.is_some_and(|stats| stats.total == 0),
    }
}

fn compare_optional<T: Ord>(
    left: Option<T>,
    right: Option<T>,
    descending: bool,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (left, right) {
        (Some(left), Some(right)) => {
            if descending {
                right.cmp(&left)
            } else {
                left.cmp(&right)
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn compare_optional_f64(
    left: Option<f64>,
    right: Option<f64>,
    descending: bool,
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (left, right) {
        (Some(left), Some(right)) => {
            if descending {
                right.total_cmp(&left)
            } else {
                left.total_cmp(&right)
            }
        }
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn sort_projects(records: &mut [ProjectRecord], query: &ProjectQuery) {
    let descending = query.direction.descending();
    fn stats(record: &ProjectRecord) -> Option<&ProjectStats> {
        record.stats.as_ref()
    }
    records.sort_by(|left, right| {
        let ordering = match query.sort {
            ProjectSort::Name => {
                let ordering = compare_ascii_text(&left.name, &right.name);
                if descending {
                    ordering.reverse()
                } else {
                    ordering
                }
            }
            ProjectSort::Open => compare_optional(
                stats(left).map(|stats| stats.open),
                stats(right).map(|stats| stats.open),
                descending,
            ),
            ProjectSort::Total => compare_optional(
                stats(left).map(|stats| stats.total),
                stats(right).map(|stats| stats.total),
                descending,
            ),
            ProjectSort::Blocked => compare_optional(
                stats(left).map(|stats| stats.blocked),
                stats(right).map(|stats| stats.blocked),
                descending,
            ),
            ProjectSort::Started => compare_optional(
                stats(left).and_then(|stats| stats.started_ms),
                stats(right).and_then(|stats| stats.started_ms),
                descending,
            ),
            ProjectSort::LastWrite => compare_optional(
                stats(left).and_then(|stats| stats.last_write_ms),
                stats(right).and_then(|stats| stats.last_write_ms),
                descending,
            ),
            ProjectSort::Progress => compare_optional_f64(
                stats(left).and_then(|stats| stats.progress_percent),
                stats(right).and_then(|stats| stats.progress_percent),
                descending,
            ),
        };
        ordering.then_with(|| left.project_id.cmp(&right.project_id))
    });
}

/// Hash stable identity and statistics. Sampling time changes on every page.
fn catalog_hash(records: &[ProjectRecord]) -> String {
    let mut hasher = Sha256::new();
    for record in records {
        let entry = serde_json::json!({
            "project_id": record.project_id,
            "name": record.name,
            "archived_at_ms": record.archived_at_ms,
            "stats": record.stats.as_ref().map(|stats| serde_json::json!({
                "total": stats.total,
                "open": stats.open,
                "blocked": stats.blocked,
                "done": stats.done,
                "cancelled": stats.cancelled,
                "started_ms": stats.started_ms,
                "last_write_ms": stats.last_write_ms,
                "project_key": stats.project_key,
                "progress_percent": stats.progress_percent,
            })),
        });
        hasher.update(entry.to_string().as_bytes());
        hasher.update(b"\n");
    }
    crate::format_hash(&hasher.finalize())
}

// ---------------------------------------------------------------------------
// viewer tasks
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Open,
    All,
}

impl Scope {
    const VALUES: [&'static str; 2] = ["open", "all"];

    fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::All => "all",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Readiness {
    Any,
    Runnable,
    Waiting,
}

impl Readiness {
    const VALUES: [&'static str; 3] = ["any", "runnable", "waiting"];

    fn parse(value: &str) -> Option<Self> {
        match value {
            "any" => Some(Self::Any),
            "runnable" => Some(Self::Runnable),
            "waiting" => Some(Self::Waiting),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Runnable => "runnable",
            Self::Waiting => "waiting",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskSort {
    Id,
    Priority,
    Status,
    Title,
    Created,
    Updated,
}

impl TaskSort {
    const VALUES: [&'static str; 6] = ["id", "priority", "status", "title", "created", "updated"];

    fn parse(value: &str) -> Option<Self> {
        match value {
            "id" => Some(Self::Id),
            "priority" => Some(Self::Priority),
            "status" => Some(Self::Status),
            "title" => Some(Self::Title),
            "created" => Some(Self::Created),
            "updated" => Some(Self::Updated),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Id => "id",
            Self::Priority => "priority",
            Self::Status => "status",
            Self::Title => "title",
            Self::Created => "created",
            Self::Updated => "updated",
        }
    }
}

pub(crate) struct TaskQuery {
    pub(crate) locate_id: Option<u64>,
    pub(crate) query: String,
    pub(crate) scope: Scope,
    pub(crate) statuses: Vec<TaskStatus>,
    pub(crate) priorities: Vec<Priority>,
    pub(crate) labels: Vec<String>,
    pub(crate) readiness: Readiness,
    pub(crate) sort: TaskSort,
    pub(crate) direction: Direction,
    pub(crate) offset: u64,
    pub(crate) limit: u64,
    pub(crate) snapshot: Option<String>,
}

pub(crate) fn task_request(value: Value) -> Result<TaskQuery, AppError> {
    let map = request_object(value)?;
    reject_unknown_keys(
        &map,
        &[
            "query",
            "scope",
            "locate_id",
            "statuses",
            "priorities",
            "labels",
            "readiness",
            "sort",
            "direction",
            "offset",
            "limit",
            "snapshot",
        ],
    )?;
    let mut statuses = enum_array_field(&map, "statuses", &STATUS_VALUES, parse_canonical_status)?;
    statuses.sort_by_key(status_rank);
    statuses.dedup();
    let mut priorities = enum_array_field(
        &map,
        "priorities",
        &PRIORITY_VALUES,
        parse_canonical_priority,
    )?;
    priorities.sort_by_key(|priority| priority_rank(*priority));
    priorities.dedup();
    Ok(TaskQuery {
        locate_id: optional_u64(&map, "locate_id")?
            .map(|id| {
                if id == 0 || id > i64::MAX as u64 {
                    Err(AppError::Usage(
                        "'locate_id' must be a positive signed 64-bit task number".into(),
                    ))
                } else {
                    Ok(id)
                }
            })
            .transpose()?,
        query: optional_string(&map, "query")?
            .unwrap_or_default()
            .trim()
            .to_string(),
        scope: enum_field(&map, "scope", &Scope::VALUES, Scope::Open, Scope::parse)?,
        statuses,
        priorities,
        labels: labels::normalize(optional_string_array(&map, "labels")?.unwrap_or_default())?,
        readiness: enum_field(
            &map,
            "readiness",
            &Readiness::VALUES,
            Readiness::Any,
            Readiness::parse,
        )?,
        sort: enum_field(
            &map,
            "sort",
            &TaskSort::VALUES,
            TaskSort::Priority,
            TaskSort::parse,
        )?,
        direction: enum_field(
            &map,
            "direction",
            &Direction::VALUES,
            Direction::Asc,
            Direction::parse,
        )?,
        offset: page_offset(optional_u64(&map, "offset")?.unwrap_or(0))?,
        limit: page_limit(optional_u64(&map, "limit")?.unwrap_or(DEFAULT_LIMIT))?,
        snapshot: nullable_string(&map, "snapshot")?,
    })
}

fn task_params(query: &TaskQuery) -> Value {
    serde_json::json!({
        "query": query.query,
        "scope": query.scope.as_str(),
        "statuses": query.statuses,
        "priorities": query.priorities,
        "labels": query.labels,
        "readiness": query.readiness.as_str(),
        "sort": query.sort.as_str(),
        "direction": query.direction.as_str(),
    })
}

pub(crate) fn tasks_token(
    project_id: &str,
    file_identity: &str,
    max_event_id: i64,
    total_count: u64,
    query: &TaskQuery,
) -> String {
    encode_token(&serde_json::json!({
        "v": PROTOCOL_VERSION,
        "kind": "tasks",
        "project": project_id,
        "file": file_identity,
        "event": max_event_id,
        "count": total_count,
        "params": task_params(query),
    }))
}

/// Validate everything except the bound count, which a valid page reuses.
pub(crate) fn validate_task_token(
    token: &str,
    project_id: &str,
    file_identity: &str,
    max_event_id: i64,
    query: &TaskQuery,
) -> Result<u64, AppError> {
    let decoded = decode_token(token)
        .ok_or_else(|| stale_snapshot("the snapshot token is not a valid v1 token"))?;
    let expected = serde_json::json!({
        "v": PROTOCOL_VERSION,
        "kind": "tasks",
        "project": project_id,
        "file": file_identity,
        "event": max_event_id,
        "params": task_params(query),
    });
    token_matches(&decoded, &expected)
        .ok_or_else(|| stale_snapshot("the task list changed since this page was requested"))
}

pub(crate) struct UpdateRequest {
    pub id: u64,
    pub expect_version: u64,
    pub changes: TaskUpdate,
}

pub(crate) fn update_request(value: Value) -> Result<UpdateRequest, AppError> {
    let map = request_object(value)?;
    reject_unknown_keys(&map, &["id", "expect_version", "changes"])?;
    let id = required_positive_u64(&map, "id")?;
    let expect_version = required_positive_u64(&map, "expect_version")?;
    let changes_value = map.get("changes").cloned().ok_or_else(|| {
        AppError::Usage(
            "the viewer update request is missing the required field 'changes'; pass an object listing the fields to change"
                .to_string(),
        )
    })?;
    let changes_map = request_object(changes_value)?;
    reject_unknown_keys(&changes_map, &EDITABLE_FIELD_NAMES)?;
    let changes = TaskUpdate {
        title: optional_string(&changes_map, "title")?,
        body: optional_string(&changes_map, "body")?,
        status: optional_enum_field(
            &changes_map,
            "status",
            &STATUS_VALUES,
            parse_canonical_status,
        )?,
        priority: optional_enum_field(
            &changes_map,
            "priority",
            &PRIORITY_VALUES,
            parse_canonical_priority,
        )?,
        labels: optional_string_array(&changes_map, "labels")?
            .map(labels::normalize)
            .transpose()?,
        deps: optional_u64_array(&changes_map, "deps")?,
        clear_deps: false,
        ..TaskUpdate::default()
    };
    // An empty change set is refused in `update` under the project lock, so
    // the message can name the task in its keyed form.
    Ok(UpdateRequest {
        id,
        expect_version,
        changes,
    })
}
