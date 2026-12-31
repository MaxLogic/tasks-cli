-- Version 5. History pages need field names, not up to 100 MiB of bodies.
-- Compute the diff without rewriting any immutable event or storing a copy.
-- NULL requests a streaming comparison in the application for snapshots
-- outside jsonb's domain (notably legacy text and escaped U+0000).
CREATE FUNCTION task_history_changes(prior_text text, current_text text)
RETURNS text[] LANGUAGE plpgsql IMMUTABLE STRICT AS $$
DECLARE
    prior_doc jsonb;
    current_doc jsonb;
BEGIN
    prior_doc := prior_text::jsonb;
    current_doc := current_text::jsonb;
    IF jsonb_typeof(prior_doc) <> 'object' OR jsonb_typeof(current_doc) <> 'object' THEN
        RETURN NULL;
    END IF;
    RETURN ARRAY(
        SELECT field FROM unnest(ARRAY['title','body','status','priority','labels','deps','attachments'])
            WITH ORDINALITY AS fields(field,ord)
        WHERE prior_doc->field <> current_doc->field
          AND prior_doc->field <> 'null'::jsonb AND current_doc->field <> 'null'::jsonb
        ORDER BY ord
    );
EXCEPTION WHEN data_exception THEN
    RETURN NULL;
END $$;

UPDATE tasks_schema SET version=5;
