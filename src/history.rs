//! Interpret immutable history events on the client. Only editable fields can
//! become a patch. The ordinary update path owns validation, conflicts and audit.
use crate::{model::TaskUpdate, AppError};
use clap::ValueEnum;
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Field {
    Title,
    Body,
    Status,
    Priority,
    Labels,
    Deps,
}

pub struct Snapshot {
    id: u64,
    display_id: String,
    event: u64,
    version: u64,
    value: Value,
}

impl Snapshot {
    pub fn from_history_reply(id: u64, event: u64, data: &Value) -> Result<Self, AppError> {
        let Some([item]) = data["items"].as_array().map(Vec::as_slice) else {
            return Err(AppError::validation(format!(
                "expected exactly one history item for event {event}"
            )));
        };
        let display_id = data["display_id"]
            .as_str()
            .ok_or_else(|| AppError::validation("history response lacks a task display ID"))?;
        Self::read(id, event, display_id.to_owned(), item)
    }

    pub fn read(id: u64, event: u64, display_id: String, item: &Value) -> Result<Self, AppError> {
        let version = item["resulting_version"].as_u64().unwrap_or_default();
        let value = &item["snapshot"];
        if version == 0
            || item["event_id"] != event
            || value["id"] != id
            || value["version"] != version
        {
            return Err(AppError::validation(format!(
                "event {event} has no matching structured task snapshot; inspect it with history --event"
            )));
        }
        Ok(Self {
            id,
            display_id,
            event,
            version,
            value: value.clone(),
        })
    }

    pub fn changes(&self, fields: &[Field]) -> Result<TaskUpdate, AppError> {
        let mut changes = TaskUpdate::default();
        for field in if fields.is_empty() {
            Field::value_variants()
        } else {
            fields
        } {
            match field {
                Field::Title => changes.title = Some(self.field("title")?),
                Field::Body => changes.body = Some(self.field("body")?),
                Field::Status => changes.status = Some(self.field("status")?),
                Field::Priority => changes.priority = Some(self.field("priority")?),
                Field::Labels => changes.labels = Some(self.field("labels")?),
                Field::Deps => changes.deps = Some(self.field("deps")?),
            }
        }
        Ok(changes)
    }

    fn field<T: serde::de::DeserializeOwned>(&self, name: &str) -> Result<T, AppError> {
        serde_json::from_value(self.value[name].clone()).map_err(|_| {
            AppError::validation(format!(
                "event {} lacks a valid {name}; use --fields to select available fields",
                self.event
            ))
        })
    }

    pub fn compare(&self, other: &Self) -> Comparison {
        let mut changes = Vec::new();
        for field in [
            "title",
            "body",
            "status",
            "priority",
            "labels",
            "deps",
            "attachments",
        ] {
            if self.value[field] != other.value[field] {
                changes.push(Difference {
                    field,
                    before: self.value[field].clone(),
                    after: other.value[field].clone(),
                });
            }
        }
        Comparison {
            id: self.id,
            display_id: self.display_id.clone(),
            from_event: self.event,
            from_version: self.version,
            to_event: other.event,
            to_version: other.version,
            changes,
        }
    }
}

#[derive(Serialize)]
pub struct Comparison {
    id: u64,
    display_id: String,
    from_event: u64,
    from_version: u64,
    to_event: u64,
    to_version: u64,
    changes: Vec<Difference>,
}

#[derive(Serialize)]
struct Difference {
    field: &'static str,
    before: Value,
    after: Value,
}

impl Comparison {
    pub fn text(&self) -> String {
        let mut text = format!(
            "Task {}: event {} (v{}) to event {} (v{})\n",
            self.display_id, self.from_event, self.from_version, self.to_event, self.to_version
        );
        if self.changes.is_empty() {
            text.push_str("No field differences.\n");
        }
        for change in &self.changes {
            text.push_str(&format!(
                "{}\nBefore: {}\nAfter: {}\n",
                change.field, change.before, change.after
            ));
        }
        text
    }
}
