//! Envelopes stay borrowed from the validated transport body. PostgreSQL
//! stores one immutable copy per project and content hash, including after
//! detach. Task quotas count active rows, including repeated references.
use super::{bad, check_route, integer, tasks::Task, Result, Write};
use crate::{
    attachment::{
        frame::UploadMetadata,
        prepare::{quota_error, BorrowedPreparedItem},
        Limits,
    },
    model::{AddedAttachment, AttachmentRecord, AttachmentSummary, AttachmentWriteState},
    output::CommandPayload,
    AppError,
};
use postgres::types::Type;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

fn state(task: Task) -> AttachmentWriteState {
    // The write response matches the first active page (page size 100).
    let attachment_count = task.retained.len() as u64;
    let items = task
        .retained
        .into_iter()
        .take(100)
        .map(|attachment| AttachmentRecord {
            attachment,
            detached_ms: None,
        })
        .collect::<Vec<_>>();
    let has_more = attachment_count > items.len() as u64;
    let next_after = items
        .last()
        .filter(|_| has_more)
        .map(|a| a.attachment.display_id.clone());
    AttachmentWriteState {
        items,
        has_more,
        next_after,
        attachment_count,
        updated_ms: task.updated_ms,
    }
}

fn check_quota(
    retained: &[AttachmentSummary],
    usage: u64,
    new_bytes: u64,
    limits: &Limits,
) -> Result<()> {
    let count = retained.len();
    if count > limits.task_count as usize {
        return Err(quota_error(
            "task_attachment_limit",
            format!(
                "{count} retained attachment rows; per-task limit is {} rows",
                limits.task_count
            ),
        ));
    }
    let bytes = retained
        .iter()
        .try_fold(0u64, |sum, a| sum.checked_add(a.stored_size))
        .ok_or_else(|| {
            quota_error(
                "task_attachment_limit",
                "retained stored-byte sum overflow".into(),
            )
        })?;
    if bytes > limits.task_stored_bytes {
        return Err(quota_error(
            "task_attachment_limit",
            format!(
                "{bytes} retained stored bytes (counted per row); per-task limit is {} bytes",
                limits.task_stored_bytes
            ),
        ));
    }
    let total = usage.checked_add(new_bytes).ok_or_else(|| {
        quota_error(
            "project_attachment_quota",
            "project stored-byte sum overflow".into(),
        )
    })?;
    if total > limits.project_stored_bytes {
        return Err(quota_error(
            "project_attachment_quota",
            format!(
                "{total} unique stored bytes including detached content; project limit is {} bytes",
                limits.project_stored_bytes
            ),
        ));
    }
    Ok(())
}

impl Write<'_, '_> {
    fn attachment_event(&mut self, task: &mut Task, operation: &str) -> Result<u64> {
        let sql = "UPDATE tasks SET version=version+1,updated_ms=$4 WHERE project_id=$1 AND id=$2 AND version=$3 RETURNING version";
        let version: i64 = self
            .db
            .query_typed_one(
                sql,
                &[
                    (&self.pid, Type::TEXT),
                    (&integer(task.row.id)?, Type::INT8),
                    (&integer(task.row.version)?, Type::INT8),
                    (&self.now, Type::INT8),
                ],
            )?
            .try_get(0)?;
        task.row.version = version as u64;
        task.updated_ms = self.now;
        self.task_event(task, operation)
    }

    pub(in crate::server) fn upload(
        &mut self,
        id: u64,
        metadata: UploadMetadata,
        items: Vec<BorrowedPreparedItem<'_>>,
    ) -> Result<Value> {
        check_route(self.resolve(&metadata.task_ref)?, id)?;
        let mut task = self.task(id, metadata.expect_version)?;
        if items.is_empty() {
            return Err(AppError::validation("attach requires at least one item"));
        }
        let sql = "SELECT coalesce(max(blob_id),0),coalesce(sum(stored_size),0)::bigint,
           (SELECT coalesce(max(attachment_id),0) FROM task_attachments WHERE project_id=$1)
           FROM attachment_blobs WHERE project_id=$1";
        let totals = self.db.query_typed_one(sql, &[(&self.pid, Type::TEXT)])?;
        let mut blob: i64 = totals.try_get(0)?;
        let usage: i64 = totals.try_get(1)?;
        let mut next: i64 = totals.try_get(2)?;
        let hashes: Vec<_> = items.iter().map(|i| i.content_sha256()).collect();
        let mut known = HashMap::new();
        let sql = "SELECT content_sha256,blob_id,stored_size FROM attachment_blobs WHERE project_id=$1 AND content_sha256=ANY($2)";
        for row in self
            .db
            .query_typed(sql, &[(&self.pid, Type::TEXT), (&hashes, Type::TEXT_ARRAY)])?
        {
            known.insert(
                row.try_get::<_, String>(0)?,
                (row.try_get::<_, i64>(1)?, row.try_get::<_, i64>(2)? as u64),
            );
        }
        let mut new_bytes = 0;
        let mut added = Vec::with_capacity(items.len());
        let mut blob_ids = Vec::with_capacity(items.len());
        for item in &items {
            let hash = item.content_sha256();
            let (blob_id, stored_size, deduplicated) = if let Some(&(id, size)) = known.get(hash) {
                (id, size, true)
            } else {
                blob = blob
                    .checked_add(1)
                    .ok_or_else(|| bad("attachment blob IDs exhausted"))?;
                let size = item.bytes().len() as u64;
                // The entire admitted request is limited to 52 MiB.
                new_bytes += size;
                known.insert(hash.to_owned(), (blob, size));
                (blob, size, false)
            };
            next = next
                .checked_add(1)
                .ok_or_else(|| bad("attachment IDs exhausted"))?;
            let a = AttachmentSummary {
                id: next as u64,
                display_id: format!("A{next}"),
                name: item.name.clone(),
                kind: item.metadata.kind.as_str().into(),
                media_type: item.metadata.media_type.into(),
                original_size: item.metadata.original_size,
                stored_size,
                sha256: hash.to_owned(),
                added_ms: self.now,
            };
            task.retained.push(a.clone());
            added.push(AddedAttachment {
                attachment: a,
                deduplicated,
            });
            blob_ids.push(blob_id);
        }
        let limits = Limits {
            project_stored_bytes: crate::attachment::prepare::project_quota(&Limits::PRODUCTION)?,
            ..Limits::PRODUCTION
        };
        check_quota(&task.retained, usage as u64, new_bytes, &limits)?;
        // Bind one new envelope at a time to bound the driver's send buffer.
        // Metadata and references travel as a single batch.
        for ((item, added), blob) in items.iter().zip(&added).zip(&blob_ids) {
            if !added.deduplicated {
                let sql = "INSERT INTO attachment_blobs(project_id,blob_id,content_sha256,original_size,codec,stored_size,created_ms,envelope)
                     VALUES($1,$2,$3,$4,$5,$6,$7,$8)";
                self.db.execute_typed(
                    sql,
                    &[
                        (&self.pid, Type::TEXT),
                        (blob, Type::INT8),
                        (&item.content_sha256(), Type::TEXT),
                        (&integer(item.metadata.original_size)?, Type::INT8),
                        (&item.metadata.codec.as_str(), Type::TEXT),
                        (&integer(added.attachment.stored_size)?, Type::INT8),
                        (&self.now, Type::INT8),
                        (&item.bytes(), Type::BYTEA),
                    ],
                )?;
            }
        }
        let event = self.attachment_event(&mut task, "attach")?;
        let ids = added
            .iter()
            .map(|a| integer(a.attachment.id))
            .collect::<Result<Vec<_>>>()?;
        let names = items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>();
        let kinds = items
            .iter()
            .map(|i| i.metadata.kind.as_str())
            .collect::<Vec<_>>();
        let media = items
            .iter()
            .map(|i| i.metadata.media_type)
            .collect::<Vec<_>>();
        let sql = "INSERT INTO task_attachments(project_id,attachment_id,task_id,blob_id,name,kind,media_type,added_event_id,added_ms)
             SELECT $1,id,$2,blob,name,kind,media,$3,$4 FROM unnest($5,$6,$7,$8,$9) AS a(id,blob,name,kind,media)";
        self.db.execute_typed(
            sql,
            &[
                (&self.pid, Type::TEXT),
                (&integer(id)?, Type::INT8),
                (&integer(event)?, Type::INT8),
                (&self.now, Type::INT8),
                (&ids, Type::INT8_ARRAY),
                (&blob_ids, Type::INT8_ARRAY),
                (&names, Type::TEXT_ARRAY),
                (&kinds, Type::TEXT_ARRAY),
                (&media, Type::TEXT_ARRAY),
            ],
        )?;
        self.output(CommandPayload::AttachmentAdd {
            id,
            display_id: self.display(id),
            status: task.row.status.to_string(),
            version: task.row.version,
            event_id: Some(event),
            attachments: added,
            attachment_state: state(task),
        })
    }

    pub(super) fn detach(
        &mut self,
        id: u64,
        expected: u64,
        ids: Vec<u64>,
    ) -> Result<CommandPayload> {
        let mut task = self.task(id, expected)?;
        let mut seen = HashSet::new();
        let ids = ids
            .into_iter()
            .filter(|id| seen.insert(*id))
            .map(integer)
            .collect::<Result<Vec<_>>>()?;
        let mut detached = Vec::new();
        let mut missing = Vec::new();
        let sql = "SELECT w.id,a.attachment_id IS NOT NULL,a.detached_event_id IS NULL
             FROM unnest($3) WITH ORDINALITY AS w(id,ord) LEFT JOIN task_attachments a
             ON a.project_id=$1 AND a.task_id=$2 AND a.attachment_id=w.id ORDER BY w.ord";
        for row in self.db.query_typed(
            sql,
            &[
                (&self.pid, Type::TEXT),
                (&integer(id)?, Type::INT8),
                (&ids, Type::INT8_ARRAY),
            ],
        )? {
            let attachment: i64 = row.try_get(0)?;
            if !row.try_get::<_, bool>(1)? {
                missing.push(format!("A{attachment}"));
            } else if row.try_get::<_, bool>(2)? {
                detached.push(attachment as u64);
            }
        }
        if !missing.is_empty() {
            return Err(AppError::NotFound(format!(
                "attachments {} do not belong to task {id}",
                missing.join(", ")
            )));
        }
        let event_id = if detached.is_empty() {
            None
        } else {
            task.retained.retain(|a| !seen.contains(&a.id));
            let event = self.attachment_event(&mut task, "detach")?;
            let sql = "UPDATE task_attachments SET detached_event_id=$4,detached_ms=$5
                 WHERE project_id=$1 AND task_id=$2 AND attachment_id=ANY($3) AND detached_event_id IS NULL";
            let count = self.db.execute_typed(
                sql,
                &[
                    (&self.pid, Type::TEXT),
                    (&integer(id)?, Type::INT8),
                    (&ids, Type::INT8_ARRAY),
                    (&integer(event)?, Type::INT8),
                    (&self.now, Type::INT8),
                ],
            )?;
            if count != detached.len() as u64 {
                return Err(bad("attachment state changed under the authority lease"));
            }
            Some(event)
        };
        Ok(CommandPayload::AttachmentDetach {
            id,
            display_id: self.display(id),
            status: task.row.status.to_string(),
            version: task.row.version,
            event_id,
            detached,
            attachment_state: state(task),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quota_counts_each_reference_and_only_new_unique_content() {
        let limits = Limits {
            task_stored_bytes: 100,
            project_stored_bytes: 120,
            ..Limits::PRODUCTION
        };
        let item = AttachmentSummary {
            id: 1,
            display_id: "A1".into(),
            name: "a".into(),
            kind: "text".into(),
            media_type: "text/plain".into(),
            original_size: 500,
            stored_size: 50,
            sha256: "a".repeat(64),
            added_ms: 0,
        };
        let mut other = item.clone();
        other.id = 2;
        other.display_id = "A2".into();
        let same = [item.clone(), other];
        check_quota(&same, 120, 0, &limits).unwrap();
        check_quota(&same, 70, 50, &limits).unwrap();
        assert!(matches!(
            check_quota(&same, 71, 50, &limits),
            Err(AppError::Coded {
                code: "project_attachment_quota",
                ..
            })
        ));
        assert!(matches!(
            check_quota(
                &same,
                120,
                0,
                &Limits {
                    task_stored_bytes: 99,
                    ..limits
                }
            ),
            Err(AppError::Coded {
                code: "task_attachment_limit",
                ..
            })
        ));
        assert!(matches!(
            check_quota(&[item], 120, 1, &limits),
            Err(AppError::Coded {
                code: "project_attachment_quota",
                ..
            })
        ));
    }
}
