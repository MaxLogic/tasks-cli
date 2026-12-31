//! Hosted viewer protocol. Task page tokens bind the authority epoch, project,
//! event watermark and query. Project pages use the catalogue digest.
use crate::error::AppError;
use crate::model::{
    Priority, TaskDetail, TaskStatus, BODY_MAX_BYTES, MAX_DEPENDENCIES, TITLE_MAX_CHARS,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::io::Read;
use std::path::Path;

/// Protocol version reported inside every viewer payload.
pub const PROTOCOL_VERSION: u8 = 1;
/// Request documents are bounded before parsing.
pub const REQUEST_MAX_BYTES: usize = 8 * 1024 * 1024;
/// Default page size for both collections.
pub const DEFAULT_LIMIT: u64 = 100;
/// Maximum page size for both collections.
pub const MAX_LIMIT: u64 = 200;

#[cfg(feature = "server")]
const SNAPSHOT_PREFIX: &str = "v1:";
const STATUS_VALUES: [&str; 7] = [
    "draft",
    "todo",
    "in-progress",
    "to-verify",
    "blocked",
    "done",
    "cancelled",
];
const PRIORITY_VALUES: [&str; 4] = ["P0", "P1", "P2", "P3"];
const OPERATIONS: [&str; 6] = ["info", "projects", "tasks", "show", "update", "archive"];
const EDITABLE_FIELD_NAMES: [&str; 6] = ["title", "body", "status", "priority", "labels", "deps"];

// ---------------------------------------------------------------------------
// Response payloads
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct ViewerInfoPayload {
    pub protocol_version: u8,
    pub selection_lookup: bool,
    pub operations: Vec<&'static str>,
    pub statuses: Vec<&'static str>,
    pub priorities: Vec<&'static str>,
    pub editable_fields: Vec<&'static str>,
    pub editable_field_limits: EditableFieldLimits,
    pub attachment_limits: AttachmentLimits,
}

/// Public L1-L6 admission limits and the image formats the viewer can preview.
#[derive(Debug, Serialize)]
pub struct AttachmentLimits {
    pub payload_bytes: u64,
    pub original_bytes: u64,
    pub task_count: u32,
    pub task_stored_bytes: u64,
    pub project_stored_bytes: u64,
    pub batch_count: u32,
    pub batch_original_bytes: u64,
    pub preview_media_types: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct EditableFieldLimits {
    pub title: TitleLimit,
    pub body: BodyLimit,
    pub status: EnumLimit,
    pub priority: EnumLimit,
    pub labels: LabelsLimit,
    pub deps: DepsLimit,
}

#[derive(Debug, Serialize)]
pub struct TitleLimit {
    pub max_chars: usize,
}

#[derive(Debug, Serialize)]
pub struct BodyLimit {
    pub max_utf8_bytes: usize,
}

#[derive(Debug, Serialize)]
pub struct EnumLimit {
    pub values: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct LabelsLimit {
    pub max_count: usize,
    pub item_max_chars: usize,
    pub item_allowed: &'static str,
}

#[derive(Debug, Serialize)]
pub struct DepsLimit {
    pub max_count: usize,
}

/// A null index proves absence within this filtered snapshot.
#[derive(Debug, Serialize)]
pub struct SelectionLocation<K> {
    pub id: K,
    pub index: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct ViewerProjectsPayload {
    pub protocol_version: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<SelectionLocation<String>>,
    pub items: Vec<ProjectItem>,
    pub total_count: u64,
    pub offset: u64,
    pub limit: u64,
    pub has_more: bool,
    pub next_offset: Option<u64>,
    pub snapshot: String,
}

#[derive(Debug, Serialize)]
pub struct ProjectItem {
    pub project_id: String,
    /// The project key (`DAK`), or null before one is assigned or when the
    /// database could not be sampled.
    pub project_key: Option<String>,
    pub name: String,
    pub roots: Vec<String>,
    pub availability: &'static str,
    pub error: Option<ProjectError>,
    pub sampled_at_ms: i64,
    pub archived_at_ms: Option<i64>,
    pub stats: Option<ProjectStats>,
}

#[derive(Debug, Serialize)]
pub struct ProjectError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectStats {
    pub total: u64,
    pub open: u64,
    pub blocked: u64,
    pub done: u64,
    pub cancelled: u64,
    pub started_ms: Option<i64>,
    pub last_write_ms: Option<i64>,
    pub progress_percent: Option<f64>,
    /// Sampled with the statistics so the cache carries it; also exposed as
    /// the item's top-level `project_key`.
    #[serde(default)]
    pub project_key: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ViewerTasksPayload {
    pub protocol_version: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<SelectionLocation<u64>>,
    pub project_key: Option<String>,
    pub items: Vec<TaskItem>,
    pub total_count: u64,
    pub offset: u64,
    pub limit: u64,
    pub has_more: bool,
    pub next_offset: Option<u64>,
    pub snapshot: String,
}

#[derive(Debug, Serialize)]
pub struct TaskItem {
    pub id: u64,
    /// `KEY-001` or `T-001`.
    pub display_id: String,
    pub title: String,
    pub status: TaskStatus,
    pub priority: Priority,
    pub version: u64,
    #[serde(default)]
    pub labels: Vec<String>,
    pub dependency_count: u64,
    pub attachment_count: u64,
    /// Prerequisites that are not done, including cancelled ones; always 0
    /// for a done or cancelled task, since it has nothing left pending.
    pub waiting_dependency_count: u64,
    /// Prerequisites in `to-verify`: counted in `waiting_dependency_count`
    /// (they still block completion) but they do not block starting.
    pub verifying_dependency_count: u64,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Serialize)]
pub struct ViewerShowPayload {
    pub protocol_version: u8,
    pub project_key: Option<String>,
    #[serde(flatten)]
    pub task: TaskDetail,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Serialize)]
pub struct ViewerUpdatePayload {
    pub protocol_version: u8,
    pub id: u64,
    pub display_id: String,
    pub status: String,
    pub version: u64,
    pub event_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_state: Option<TaskWriteState>,
}

/// Optional, bounded post-update state, captured before the write commits.
#[derive(Debug, Serialize)]
pub struct TaskWriteState {
    pub detail: ViewerShowPayload,
    pub row: TaskItem,
    pub has_dependents: bool,
}

/// Protocol surface advertised to an authenticated viewer.
pub fn info() -> ViewerInfoPayload {
    let limits = crate::attachment::Limits::PRODUCTION;
    let operations = OPERATIONS.to_vec();
    ViewerInfoPayload {
        protocol_version: PROTOCOL_VERSION,
        selection_lookup: true,
        operations,
        statuses: STATUS_VALUES.to_vec(),
        priorities: PRIORITY_VALUES.to_vec(),
        editable_fields: EDITABLE_FIELD_NAMES.to_vec(),
        attachment_limits: AttachmentLimits {
            payload_bytes: limits.payload_bytes,
            original_bytes: limits.original_bytes,
            task_count: limits.task_count,
            task_stored_bytes: limits.task_stored_bytes,
            project_stored_bytes: limits.project_stored_bytes,
            batch_count: limits.batch_count,
            batch_original_bytes: limits.batch_original_bytes,
            preview_media_types: vec![
                "image/png",
                "image/jpeg",
                "image/gif",
                "image/webp",
                "image/bmp",
            ],
        },
        editable_field_limits: EditableFieldLimits {
            title: TitleLimit {
                max_chars: TITLE_MAX_CHARS,
            },
            body: BodyLimit {
                max_utf8_bytes: BODY_MAX_BYTES,
            },
            status: EnumLimit {
                values: STATUS_VALUES.to_vec(),
            },
            priority: EnumLimit {
                values: PRIORITY_VALUES.to_vec(),
            },
            labels: LabelsLimit {
                max_count: 32,
                item_max_chars: 64,
                item_allowed: "ASCII letters, digits and -_.:",
            },
            deps: DepsLimit {
                max_count: MAX_DEPENDENCIES,
            },
        },
    }
}

// ---------------------------------------------------------------------------
// Request reading and strict parsing
// ---------------------------------------------------------------------------

fn read_request_bytes(path: &Path) -> Result<Vec<u8>, AppError> {
    let bytes = if path == Path::new("-") {
        let mut bytes = Vec::new();
        std::io::stdin()
            .take(REQUEST_MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| AppError::io_op("read the viewer request from stdin", error))?;
        bytes
    } else {
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .map_err(|error| AppError::io_path("open the viewer request file", path, error))?
            .take(REQUEST_MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| AppError::io_path("read the viewer request file", path, error))?;
        bytes
    };
    if bytes.len() > REQUEST_MAX_BYTES {
        return Err(AppError::Usage(format!(
            "the viewer request is {} bytes; the limit is {REQUEST_MAX_BYTES} bytes (8 MiB). Send only the query document",
            bytes.len()
        )));
    }
    Ok(bytes)
}

fn parse_request(bytes: &[u8]) -> Result<Value, AppError> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(AppError::Usage(
            "the viewer request is empty; send a JSON object".to_string(),
        ));
    }
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let value = StrictValue::deserialize(&mut deserializer).map_err(|error| {
        AppError::Usage(format!("the viewer request is not valid JSON: {error}"))
    })?;
    deserializer.end().map_err(|error| {
        AppError::Usage(format!(
            "the viewer request has content after the JSON document: {error}"
        ))
    })?;
    Ok(value.0)
}

pub fn read_request_document(path: &Path) -> Result<Value, AppError> {
    parse_request(&read_request_bytes(path)?)
}

/// A `serde_json::Value` that rejects duplicated object keys at every level.
#[derive(Debug)]
struct StrictValue(Value);

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        deserializer
            .deserialize_any(StrictValueVisitor)
            .map(StrictValue)
    }
}

struct StrictValueVisitor;

impl<'de> serde::de::Visitor<'de> for StrictValueVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E>
    where
        E: serde::de::Error,
    {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("non-finite JSON numbers are not supported"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_string()))
    }

    fn visit_string<E>(self, value: String) -> Result<Value, E> {
        Ok(Value::String(value))
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        StrictValue::deserialize(deserializer).map(|value| value.0)
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Value, A::Error>
    where
        A: serde::de::SeqAccess<'de>,
    {
        let mut items = Vec::new();
        while let Some(item) = sequence.next_element::<StrictValue>()? {
            items.push(item.0);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A>(self, mut source: A) -> Result<Value, A::Error>
    where
        A: serde::de::MapAccess<'de>,
    {
        let mut map = Map::new();
        while let Some(key) = source.next_key::<String>()? {
            if map.contains_key(&key) {
                return Err(serde::de::Error::custom(format!(
                    "duplicate JSON key '{key}'; each field may appear only once"
                )));
            }
            let value = source.next_value::<StrictValue>()?;
            map.insert(key, value.0);
        }
        Ok(Value::Object(map))
    }
}

#[derive(Debug, Serialize)]
pub struct ViewerArchivePayload {
    pub protocol_version: u8,
    pub archived_at_ms: Option<i64>,
}

#[cfg(feature = "server")]
mod hosted;
#[cfg(feature = "server")]
pub(crate) use hosted::*;
