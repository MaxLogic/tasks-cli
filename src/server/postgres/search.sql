-- Version 3. This index is derived from the task row in the same transaction.
-- Keep documents well below the 1 MiB tsvector and 16383 position limits.
-- Part zero denotes a single vector. Positive parts form one large document.
CREATE TABLE task_search (
    project_id text, task_id bigint, part integer, document tsvector NOT NULL,
    PRIMARY KEY(project_id, task_id, part),
    FOREIGN KEY(project_id, task_id) REFERENCES tasks ON DELETE CASCADE
);

-- Use the same word boundaries for titles, bodies and queries. In particular,
-- punctuation cannot introduce operators or turn a path into one long token.
CREATE FUNCTION search_words(source text) RETURNS text
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
RETURN regexp_replace(lower(source COLLATE pg_unicode_fast), '[^[:alnum:]]+', ' ', 'g');

CREATE FUNCTION search_parts(title text, body bytea)
RETURNS TABLE(part integer, document tsvector)
LANGUAGE plpgsql AS $func$
DECLARE
    words text;
    heading tsvector = setweight(to_tsvector('simple',search_words(title)), 'A');
BEGIN
    -- PostgreSQL text cannot hold NUL. Quote original backslashes as octal
    -- before replacing NUL in the index input, leaving the stored bytes intact.
    IF position(decode('00','hex') IN body) = 0 THEN
        words := convert_from(body,'UTF8');
    ELSE
        words := convert_from(decode(replace(replace(encode(body,'escape'),
                     $$\\$$, $$\134$$), $$\000$$, ' '), 'escape'), 'UTF8');
    END IF;
    words := search_words(words);
    IF octet_length(words) <= 24576 THEN
        RETURN QUERY SELECT 0, heading || to_tsvector('simple',words);
        RETURN;
    END IF;
    RETURN QUERY SELECT 1, heading;
    -- Group on a running byte count so no indexed word straddles a boundary.
    -- The simple dictionary ignores lexemes of 2047 bytes or more.
    RETURN QUERY
        SELECT 2 + (n/24576)::integer,
               to_tsvector('simple', string_agg(word,' ' ORDER BY ord))
        FROM (
            SELECT word, ord, sum(octet_length(word)+1) OVER (ORDER BY ord) AS n
            FROM string_to_table(words,' ') WITH ORDINALITY AS w(word,ord)
            WHERE octet_length(word) BETWEEN 1 AND 2046
        ) AS tokens GROUP BY n/24576;
END
$func$;

CREATE FUNCTION index_task() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP='UPDATE' THEN
        IF NEW.title=OLD.title AND NEW.body=OLD.body THEN RETURN NEW; END IF;
        DELETE FROM task_search WHERE (project_id,task_id)=(OLD.project_id,OLD.id);
    END IF;
    INSERT INTO task_search SELECT NEW.project_id,NEW.id,s.* FROM search_parts(NEW.title,NEW.body) s;
    RETURN NEW;
END $$;

INSERT INTO task_search SELECT t.project_id,t.id,s.*
FROM tasks t CROSS JOIN LATERAL search_parts(t.title,t.body) s;

-- The built-in GIN array operator class can intersect project and text
-- postings before fetching any heap pages, without requiring btree_gin.
CREATE INDEX task_search_terms ON task_search USING gin(document,(ARRAY[project_id]));
CREATE INDEX task_search_long ON task_search(project_id,task_id) WHERE part>0;
CREATE TRIGGER update_search AFTER INSERT OR UPDATE OF title,body ON tasks
FOR EACH ROW EXECUTE FUNCTION index_task();

ANALYZE task_search;
UPDATE tasks_schema SET version=3;
