//! Ranked queries are composed only from quoted dictionary output. The user's
//! string is a bound value, never SQL or tsquery syntax.
use super::{
    reads::{integer, substring, summary, SUMMARY},
    Result,
};
use crate::{output::CommandPayload, server::postgres::validation::validate_limit, AppError};
use postgres::{types::Type, Transaction};

const RANKED: &str = r#"
WITH input AS MATERIALIZED (
    SELECT search_words($2) words
), terms AS MATERIALIZED (
    SELECT (string_agg(term,' & '))::tsquery required,
           (string_agg(term,' | '))::tsquery scoring,
           array_agg(term::tsquery) parts
    FROM (
        SELECT array_to_tsvector(ARRAY[word])::text || CASE WHEN $3 THEN ':*' ELSE '' END term
        FROM input, unnest(tsvector_to_array(to_tsvector('simple',words))) word
        WHERE NOT EXISTS (SELECT FROM string_to_table(words,' ') w WHERE octet_length(w)>=2047)
    ) q
), hits AS (
    SELECT s.task_id, ts_rank(s.document,q.scoring) score
    FROM terms q JOIN task_search s ON s.document @@ q.required
    WHERE ARRAY[s.project_id] @> ARRAY[$1] AND s.project_id=$1 AND s.part=0
    UNION ALL
    -- For long documents AND can span multiple vectors. Count each term
    -- once and use its best occurrence, independent of how many parts match.
    SELECT task_id, avg(best)::real score
    FROM (
        SELECT s.task_id, t.ord, max(t.score) best
        FROM terms q JOIN task_search s ON s.document @@ q.scoring
        -- Detoast the matching part once, not once for every query word.
        -- The one-row CTE is local to this part, so no document-wide spool.
        CROSS JOIN LATERAL (
            WITH part AS MATERIALIZED (SELECT s.document || ''::tsvector AS doc)
            SELECT ord, ts_rank(doc,word) AS score
            FROM part, unnest(q.parts) WITH ORDINALITY AS w(word,ord)
            WHERE doc @@ word
        ) t
        WHERE ARRAY[s.project_id] @> ARRAY[$1] AND s.project_id=$1 AND s.part>0
        GROUP BY s.task_id,t.ord
    ) matches GROUP BY task_id
    HAVING count(*)=(SELECT cardinality(parts) FROM terms)
)
"#;

pub(super) struct Search {
    pub text: String,
    pub ranked: bool,
    pub prefix: bool,
    pub label: Option<String>,
    pub after: Option<u64>,
    pub offset: u64,
    pub limit: usize,
}

impl Search {
    pub(super) fn page(
        self,
        db: &mut Transaction<'_>,
        pid: &str,
        key: Option<&str>,
    ) -> Result<CommandPayload> {
        if self.ranked && self.after.is_some() || !self.ranked && (self.prefix || self.offset != 0)
        {
            return Err(AppError::validation(
                "invalid search cursor or prefix combination",
            ));
        }
        let limit = validate_limit(self.limit)?;
        let fetch = (limit + 1) as i64;
        let label = crate::labels::filter(self.label.as_deref())?;
        let rows = if self.ranked {
            if self.text.len() > 4096
                || !(1..=64).contains(&self.text.split_whitespace().count())
                || self.offset > i64::MAX as u64
            {
                return Err(AppError::validation(
                    "ranked search requires 1-64 words, at most 4096 bytes, a valid offset and limit",
                ));
            }
            let sql = format!(
                "{RANKED}, page AS (
                     SELECT h.task_id,h.score FROM hits h
                     WHERE $4 IS NULL OR EXISTS (SELECT FROM task_labels l
                         WHERE l.project_id=$1 AND l.task_id=h.task_id AND l.label=$4)
                     ORDER BY h.score DESC,h.task_id LIMIT $5 OFFSET $6
                 )
                 SELECT {SUMMARY} FROM page h JOIN tasks t ON t.project_id=$1 AND t.id=h.task_id
                 ORDER BY h.score DESC,t.id"
            );
            db.query_typed(
                &sql,
                &[
                    (&pid, Type::TEXT),
                    (&self.text.replace('\0', " "), Type::TEXT),
                    (&self.prefix, Type::BOOL),
                    (&label, Type::TEXT),
                    (&fetch, Type::INT8),
                    (&integer(self.offset)?, Type::INT8),
                ],
            )?
        } else {
            if self.text.is_empty() {
                return Err(AppError::validation(
                    "tasks search: the search text is empty; pass a non-empty search argument",
                ));
            }
            let needle = self.text.to_ascii_lowercase().into_bytes();
            let sql = format!(
                "SELECT {SUMMARY} FROM tasks t WHERE t.project_id=$1 AND t.id>$3
                 AND ($4 IS NULL OR EXISTS (SELECT FROM task_labels l
                   WHERE l.project_id=$1 AND l.task_id=t.id AND l.label=$4))
                 AND {literal} ORDER BY t.id LIMIT $5",
                literal = substring(&needle),
            );
            db.query_typed(
                &sql,
                &[
                    (&pid, Type::TEXT),
                    (&needle, Type::BYTEA),
                    (&integer(self.after.unwrap_or(0))?, Type::INT8),
                    (&label, Type::TEXT),
                    (&fetch, Type::INT8),
                ],
            )?
        };
        let has_more = rows.len() > limit;
        let items = rows
            .iter()
            .take(limit)
            .map(|row| summary(row, key))
            .collect::<Result<Vec<_>>>()?;
        Ok(if self.ranked {
            CommandPayload::SearchRanked {
                items,
                has_more,
                next_offset: has_more.then_some(self.offset + limit as u64),
            }
        } else {
            CommandPayload::Search {
                next_after: items.last().map(|t| t.id),
                items,
                has_more,
            }
        })
    }
}
