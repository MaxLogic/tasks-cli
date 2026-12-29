//! A held cursor on the leased writer copies the entire export into PostgreSQL
//! temporary storage at COMMIT. Instead, hand the snapshot to a short-lived
//! read-only transaction and fetch bounded batches through its portal.
use super::{bad, reads::ACTIVE_ATTACHMENTS, session, Authority, Result};
use crate::{
    markdown::write_canonical_frame,
    model::{render_keyed_task_id, AttachmentSummary},
};
use postgres::{Client, IsolationLevel};
use std::io::Write;
use uuid::Uuid;

impl Authority {
    pub(in crate::server) fn export_reader(&self) -> Result<Client> {
        let mut reader = session(&self.export_config)?;
        reader.batch_execute(
            "SET application_name='tasks-export'; SET default_transaction_read_only=on;
             SET statement_timeout='15s'; SET transaction_timeout='300s';
             SET idle_in_transaction_session_timeout='300s'",
        )?;
        Ok(reader)
    }

    pub(in crate::server) fn write_markdown(
        &self,
        db: &mut Client,
        server: Uuid,
        project: Uuid,
        out: &mut impl Write,
    ) -> Result<usize> {
        let mut tx = db
            .build_transaction()
            .read_only(true)
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()?;
        {
            // Importing the writer's snapshot also rejects a reader pointed
            // at a different database. SET TRANSACTION requires a literal.
            let mut writer = self.lock_conn()?;
            let mut snapshot = writer.client.build_transaction().read_only(true).start()?;
            let token: String = snapshot
                .query_one("SELECT pg_export_snapshot()", &[])?
                .try_get(0)?;
            if token.is_empty() || !token.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
                return Err(bad("invalid PostgreSQL export snapshot identifier"));
            }
            tx.batch_execute(&format!("SET TRANSACTION SNAPSHOT '{token}'"))?;
            snapshot.commit()?;
        }

        let pid = project.to_string();
        let meta = tx.query_one(
            "SELECT p.project_key, p.rules_markdown, a.attachments, a.tasks
             FROM project p JOIN projects USING(project_id)
             CROSS JOIN (SELECT count(*) attachments, count(DISTINCT task_id) tasks
               FROM task_attachments WHERE project_id=$1 AND detached_event_id IS NULL) a
             WHERE p.project_id=$1 AND EXISTS(SELECT FROM server_identity WHERE server_id=$2)",
            &[&pid, &server.to_string()],
        )?;
        let key = meta.try_get::<_, Option<&str>>(0)?;
        let rules = text(meta.try_get(1)?)?;
        let attachments: i64 = meta.try_get(2)?;
        let tasks: i64 = meta.try_get(3)?;
        out.write_all(
            b"# Task Backlog\n\n> Snapshot export. Recover the ledger from a PostgreSQL backup.\n",
        )?;
        writeln!(out, "> Snapshot export omits attachment bytes; {attachments} attachment(s) on {tasks} task(s) are listed as metadata.")?;
        write!(
            out,
            "\nTask schema: 1\n\nProject: {project}\n\n## Rules\n\n"
        )?;
        write_canonical_frame(out, "rules", rules)?;
        out.write_all(b"\n\n")?;

        let sql = format!(
            r#"
            SELECT t.id,t.title,t.body,t.version,t.priority,t.status,
               ARRAY(SELECT d.depends_on_id FROM dependencies d
                     WHERE d.project_id=t.project_id AND d.task_id=t.id ORDER BY d.depends_on_id),
               ARRAY(SELECT l.label FROM task_labels l
                     WHERE l.project_id=t.project_id AND l.task_id=t.id ORDER BY l.label COLLATE "C"),
               {ACTIVE_ATTACHMENTS}
            FROM tasks t WHERE t.project_id=$1
            ORDER BY CASE t.status WHEN 'draft' THEN 0 WHEN 'todo' THEN 1 WHEN 'in-progress' THEN 2
             WHEN 'to-verify' THEN 3 WHEN 'blocked' THEN 4 WHEN 'done' THEN 5 WHEN 'cancelled' THEN 6 ELSE 7 END,t.id"#
        );
        let portal = tx.bind(&sql, &[&pid])?;
        let mut count = 0;
        let mut heading = String::new();
        // At most eight 1 MiB bodies per fetch, borrowed from the rows.
        // Metadata and dependencies arrive with the batch, never per-task.
        loop {
            let rows = tx.query_portal(&portal, 8)?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                let status: &str = row.try_get(5)?;
                if status != heading {
                    write!(out, "## {status}\n\n")?;
                    heading = status.to_owned();
                }
                let display = |n: i64| render_keyed_task_id(key, n as u64);
                let id = display(row.try_get(0)?);
                let title: &str = row.try_get(1)?;
                let body = text(row.try_get(2)?)?;
                let version: i64 = row.try_get(3)?;
                let priority: &str = row.try_get(4)?;
                let deps = row
                    .try_get::<_, Vec<i64>>(6)?
                    .into_iter()
                    .map(display)
                    .collect::<Vec<_>>()
                    .join(", ");
                let labels: Vec<String> = row.try_get(7)?;
                write!(
                    out,
                    "### {id} {title}\nStatus: {status}\nVersion: {version}\nDepends on: {deps}\n"
                )?;
                if !labels.is_empty() {
                    writeln!(out, "Labels: {}", labels.join(", "))?;
                }
                write!(out, "Priority: {priority}\nBody:\n")?;
                write_canonical_frame(out, "body", body)?;
                let retained: Vec<AttachmentSummary> = serde_json::from_str(row.try_get(8)?)?;
                if !retained.is_empty() {
                    writeln!(
                        out,
                        "<!-- tasks-cli:canonical-v1:attachments count={} -->",
                        retained.len()
                    )?;
                    for a in retained {
                        writeln!(
                            out,
                            "- A{} {} ({}, {} bytes, sha256 {})",
                            a.id, a.name, a.media_type, a.original_size, a.sha256
                        )?;
                    }
                    writeln!(out, "<!-- tasks-cli:canonical-v1:end-attachments -->")?;
                }
                out.write_all(b"\n")?;
                count += 1;
            }
        }
        tx.commit()?;
        Ok(count)
    }
}

fn text(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| bad("stored Markdown is not UTF-8"))
}
