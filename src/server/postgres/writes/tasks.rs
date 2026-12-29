use super::{bad, check_version, integer, Result, Write};
use crate::{
    attachment::prepare::references,
    labels,
    model::{AttachmentSummary, TaskStatus, TaskSummary, TaskUpdate, MAX_DEPENDENCIES},
    output::CommandPayload,
    remote::protocol::CreateTask,
    server::postgres::reads::{self, ACTIVE_ATTACHMENTS, SUMMARY},
    viewer::{self, TaskItem, TaskWriteState, ViewerUpdatePayload},
    AppError,
};
use postgres::types::Type;
use serde_json::json;

pub(super) struct Task {
    pub row: TaskSummary,
    pub body: String,
    pub retained: Vec<AttachmentSummary>,
    pub updated_ms: i64,
}

fn dependencies(mut ids: Vec<u64>, id: u64, name: &str) -> Result<Vec<u64>> {
    if ids.len() > MAX_DEPENDENCIES {
        return Err(AppError::validation(format!(
            "{name} has {} dependencies; the limit is {MAX_DEPENDENCIES}",
            ids.len()
        )));
    }
    ids.sort_unstable();
    if let Some(pair) = ids.windows(2).find(|pair| pair[0] == pair[1]) {
        return Err(AppError::validation(format!(
            "{name} lists dependency {} more than once",
            pair[0]
        )));
    }
    if ids.contains(&id) {
        return Err(AppError::validation(format!(
            "{name} lists itself as a dependency"
        )));
    }
    Ok(ids)
}

fn validate_text(who: &str, title: &str, body: &str) -> Result<()> {
    crate::server::postgres::validation::validate_title_body(who, title, body)?;
    if title.contains('\0') {
        return Err(AppError::validation("task title cannot contain NUL"));
    }
    Ok(())
}

fn validate_edit(changes: &TaskUpdate, name: &str, viewer: bool) -> Result<()> {
    if changes.title.is_none()
        && changes.body.is_none()
        && changes.status.is_none()
        && changes.priority.is_none()
        && changes.deps.is_none()
        && !changes.clear_deps
        && changes.labels.is_none()
        && changes.add_labels.is_empty()
        && changes.remove_labels.is_empty()
    {
        return Err(AppError::Usage(if viewer {
            format!("viewer update {name}: the changes object is empty; pass at least one of title, body, status, priority, labels, deps")
        } else {
            format!("update {name}: no changes requested; pass at least one of --title, --body-file, --status, --deps, --clear-deps, --labels, --clear-labels, --add-label, --remove-label or --priority")
        }));
    }
    if changes.labels.is_some()
        && !(changes.add_labels.is_empty() && changes.remove_labels.is_empty())
    {
        return Err(AppError::Usage(format!("update {name}: --labels/--clear-labels cannot be combined with --add-label or --remove-label")));
    }
    if changes.deps.is_some() && changes.clear_deps {
        return Err(AppError::Usage(format!(
            "update {name}: --deps and --clear-deps cannot be combined"
        )));
    }
    Ok(())
}

impl Write<'_, '_> {
    pub(super) fn task(&mut self, id: u64, expected: u64) -> Result<Task> {
        let sql = format!(
            "SELECT {SUMMARY}, t.body,t.updated_ms,{ACTIVE_ATTACHMENTS}
             FROM tasks t WHERE t.project_id=$1 AND t.id=$2 FOR UPDATE"
        );
        let row = self
            .db
            .query_typed_opt(&sql, &[(&self.pid, Type::TEXT), (&integer(id)?, Type::INT8)])?
            .ok_or_else(|| {
                AppError::NotFound(format!(
                    "task {} not found in project {}; run tasks list to see the IDs in this project",
                    self.display(id), self.pid
                ))
            })?;
        let task = reads::summary(&row, self.key.as_deref())?;
        check_version(expected, task.version)?;
        Ok(Task {
            row: task,
            body: reads::utf8(row.try_get("body")?)?,
            retained: serde_json::from_str(row.try_get("retained")?)?,
            updated_ms: row.try_get("updated_ms")?,
        })
    }

    pub(super) fn task_event(&mut self, task: &Task, operation: &str) -> Result<u64> {
        let row = &task.row;
        self.event(
            Some(row.id),
            operation,
            row.version,
            json!({
                "id":row.id,"title":row.title,"body":task.body,"status":row.status,
                "priority":row.priority,"version":row.version,"labels":row.labels,
                "deps":row.deps,"attachments":references(&task.retained)
            }),
        )
    }

    /// One reverse traversal checks *all* proposed edges. UNION visits each
    /// descendant once, including in a graph with many paths to the same task.
    fn check_deps(
        &mut self,
        task: &TaskSummary,
        check_cycle: bool,
        completing: bool,
    ) -> Result<()> {
        if task.deps.is_empty() {
            return Ok(());
        }
        let deps: Vec<i64> = task
            .deps
            .iter()
            .copied()
            .map(integer)
            .collect::<Result<_>>()?;
        let sql = "WITH RECURSIVE children(id) AS (
                SELECT task_id FROM dependencies WHERE project_id=$1 AND depends_on_id=$2 AND $4
                UNION
                SELECT d.task_id FROM children c JOIN dependencies d ON d.project_id=$1 AND d.depends_on_id=c.id
             )
             SELECT r.id,t.status,c.id IS NOT NULL FROM unnest($3) AS r(id)
             LEFT JOIN tasks t ON t.project_id=$1 AND t.id=r.id LEFT JOIN children c ON c.id=r.id
             ORDER BY r.id";
        let rows = self.db.query_typed(
            sql,
            &[
                (&self.pid, Type::TEXT),
                (&integer(task.id)?, Type::INT8),
                (&deps, Type::INT8_ARRAY),
                (&check_cycle, Type::BOOL),
            ],
        )?;
        let mut open = Vec::new();
        for row in rows {
            let dep = row.try_get::<_, i64>(0)? as u64;
            let status: &str = row.try_get::<_, Option<&str>>(1)?.ok_or_else(|| {
                AppError::validation(format!(
                    "{} depends on {}, which does not exist in this project",
                    task.display_id,
                    self.display(dep)
                ))
            })?;
            if row.try_get::<_, bool>(2)? {
                return Err(AppError::validation(format!(
                    "{} cannot depend on {} because this edge would create a cycle",
                    task.display_id,
                    self.display(dep)
                )));
            }
            if completing && !matches!(status, "done" | "cancelled") {
                open.push((dep, status.to_owned()));
            }
        }
        if !open.is_empty() {
            let listed = open
                .iter()
                .map(|(id, status)| format!("{} ({status})", self.display(*id)))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(AppError::OpenPrerequisites {
                task:task.id, key:self.key.clone(), prerequisites:open,
                message: format!(
                    "update {}: cannot mark done while prerequisites are not done or cancelled: {listed}; complete or cancel them first, in dependency order (project {})",
                    task.display_id, self.pid
                ),
            });
        }
        Ok(())
    }

    // Only delete removed edges. The unique constraint makes retaining an
    // existing edge cheap and avoids a delete/insert ordering dependency.
    fn relations(
        &mut self,
        row: &TaskSummary,
        deps_changed: bool,
        labels_changed: bool,
    ) -> Result<()> {
        if deps_changed {
            let deps: Vec<i64> = row
                .deps
                .iter()
                .copied()
                .map(integer)
                .collect::<Result<_>>()?;
            let sql = "WITH removed AS (DELETE FROM dependencies WHERE project_id=$1 AND task_id=$2 AND NOT (depends_on_id=ANY($3)))
                 INSERT INTO dependencies(project_id,task_id,depends_on_id) SELECT $1,$2,unnest($3) ON CONFLICT DO NOTHING";
            self.db.execute_typed(
                sql,
                &[
                    (&self.pid, Type::TEXT),
                    (&integer(row.id)?, Type::INT8),
                    (&deps, Type::INT8_ARRAY),
                ],
            )?;
        }
        if labels_changed {
            let sql = "WITH removed AS (DELETE FROM task_labels WHERE project_id=$1 AND task_id=$2 AND NOT (label=ANY($3)))
                 INSERT INTO task_labels(project_id,task_id,label) SELECT $1,$2,unnest($3) ON CONFLICT DO NOTHING";
            self.db.execute_typed(
                sql,
                &[
                    (&self.pid, Type::TEXT),
                    (&integer(row.id)?, Type::INT8),
                    (&row.labels, Type::TEXT_ARRAY),
                ],
            )?;
        }
        Ok(())
    }

    pub(super) fn create(&mut self, v: CreateTask) -> Result<CommandPayload> {
        let id = u64::try_from(self.next_task)
            .ok()
            .filter(|n| *n > 0 && *n < i64::MAX as u64)
            .ok_or_else(|| bad("task IDs exhausted"))?;
        let display_id = self.display(id);
        validate_text(
            &format!("create in project {}", self.pid),
            &v.title,
            &v.body,
        )?;
        let deps = v
            .deps
            .iter()
            .map(|s| self.resolve(s))
            .collect::<Result<Vec<_>>>()?;
        let row = TaskSummary {
            id,
            display_id: display_id.clone(),
            title: v.title,
            priority: v.priority,
            status: v.status,
            version: 1,
            labels: labels::normalize(v.labels)?,
            deps: dependencies(deps, id, &display_id)?,
            attachment_count: 0,
        };
        // A fresh ID cannot have dependents, since both edge endpoints are FKs.
        self.check_deps(&row, false, false)?;
        let status = row.status.to_string();
        let sql = "WITH allocated AS (
               UPDATE project SET next_task_number=next_task_number+1 WHERE project_id=$1 AND next_task_number=$2
               RETURNING project_id)
             INSERT INTO tasks(project_id,id,title,body,status,version,created_ms,updated_ms,priority)
             SELECT project_id,$2,$3,$4,$5,1,$6,$6,$7 FROM allocated RETURNING id";
        self.db.query_typed_one(
            sql,
            &[
                (&self.pid, Type::TEXT),
                (&self.next_task, Type::INT8),
                (&row.title, Type::TEXT),
                (&v.body.as_bytes(), Type::BYTEA),
                (&status, Type::TEXT),
                (&self.now, Type::INT8),
                (&row.priority.to_string(), Type::TEXT),
            ],
        )?;
        self.relations(&row, !row.deps.is_empty(), !row.labels.is_empty())?;
        let task = Task {
            row,
            body: v.body,
            retained: vec![],
            updated_ms: self.now,
        };
        let event_id = Some(self.task_event(&task, "create")?);
        Ok(CommandPayload::Create {
            id,
            display_id,
            status,
            version: 1,
            event_id,
        })
    }

    pub(super) fn update(
        &mut self,
        id: u64,
        expected: u64,
        changes: TaskUpdate,
        viewer: bool,
    ) -> Result<CommandPayload> {
        let display_id = self.display(id);
        validate_edit(&changes, &display_id, viewer)?;
        let deps = changes
            .deps
            .or_else(|| changes.clear_deps.then(Vec::new))
            .map(|v| dependencies(v, id, &display_id))
            .transpose()?;
        let mut task = self.task(id, expected)?;
        let row = &mut task.row;
        let next_labels = if let Some(labels) = changes.labels {
            labels::normalize(labels)?
        } else {
            let remove = labels::normalize(changes.remove_labels)?;
            let mut merged = row
                .labels
                .iter()
                .filter(|s| !remove.contains(s))
                .cloned()
                .collect::<Vec<_>>();
            merged.extend(changes.add_labels);
            labels::normalize(merged)?
        };
        let labels_changed = next_labels != row.labels;
        row.labels = next_labels;
        let deps_changed = deps.as_ref().is_some_and(|v| v != &row.deps);
        if let Some(deps) = deps {
            row.deps = deps;
        }
        let completing = changes.status == Some(TaskStatus::Done) && row.status != TaskStatus::Done;
        let changed = deps_changed
            || labels_changed
            || changes.title.as_ref().is_some_and(|v| v != &row.title)
            || changes.body.as_ref().is_some_and(|v| v != &task.body)
            || changes.status.as_ref().is_some_and(|v| v != &row.status)
            || changes.priority.is_some_and(|v| v != row.priority);
        let event_id = if changed {
            if let Some(v) = changes.title {
                row.title = v;
            }
            let body_changed = changes.body.is_some();
            if let Some(v) = changes.body {
                task.body = v;
            }
            if let Some(v) = changes.status {
                row.status = v;
            }
            if let Some(v) = changes.priority {
                row.priority = v;
            }
            validate_text(
                &format!("update {display_id} in project {}", self.pid),
                &row.title,
                &task.body,
            )?;
            if deps_changed || completing {
                self.check_deps(row, deps_changed, completing)?;
            }
            let sql = "UPDATE tasks SET title=$4,body=coalesce($5,body),status=$6,priority=$7,version=version+1,updated_ms=$8
                 WHERE project_id=$1 AND id=$2 AND version=$3 RETURNING version";
            self.db.query_typed_one(
                sql,
                &[
                    (&self.pid, Type::TEXT),
                    (&integer(id)?, Type::INT8),
                    (&integer(expected)?, Type::INT8),
                    (&row.title, Type::TEXT),
                    (&body_changed.then_some(task.body.as_bytes()), Type::BYTEA),
                    (&row.status.to_string(), Type::TEXT),
                    (&row.priority.to_string(), Type::TEXT),
                    (&self.now, Type::INT8),
                ],
            )?;
            row.version += 1;
            self.relations(row, deps_changed, labels_changed)?;
            Some(self.task_event(&task, "update")?)
        } else {
            None
        };
        let status = task.row.status.to_string();
        let version = task.row.version;
        drop(task);
        let task_state = self.write_state(id)?;
        Ok(if viewer {
            CommandPayload::ViewerUpdate(ViewerUpdatePayload {
                protocol_version: viewer::PROTOCOL_VERSION,
                id,
                display_id,
                status,
                version,
                event_id,
                task_state,
            })
        } else {
            CommandPayload::Update {
                id,
                display_id,
                status,
                version,
                event_id,
                task_state,
            }
        })
    }

    fn write_state(&mut self, id: u64) -> Result<Option<TaskWriteState>> {
        let key = self.key.as_deref();
        let details = match reads::details(
            self.db,
            &self.pid,
            key,
            &[integer(id)?],
            true,
            true,
            1024 * 1024,
        ) {
            Ok(details) => details,
            Err(AppError::ResponseLimit(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        let (detail, has_dependents) = details.viewer(key)?;
        let task = &detail.task;
        let mut waiting = 0;
        let mut verifying = 0;
        if !task.status.is_terminal() {
            for dep in &task.dependency_summaries {
                waiting += u64::from(dep.status != TaskStatus::Done);
                verifying += u64::from(dep.status == TaskStatus::ToVerify);
            }
        }
        let row = TaskItem {
            id,
            display_id: task.display_id.clone(),
            title: task.title.clone(),
            status: task.status.clone(),
            priority: task.priority,
            version: task.version,
            labels: task.labels.clone(),
            dependency_count: task.deps.len() as u64,
            attachment_count: task.attachments.len() as u64,
            waiting_dependency_count: waiting,
            verifying_dependency_count: verifying,
            created_ms: detail.created_ms,
            updated_ms: detail.updated_ms,
        };
        Ok(Some(TaskWriteState {
            detail,
            row,
            has_dependents,
        }))
    }
}
