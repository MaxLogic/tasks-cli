-- One namespace for the authority. Local numbers are never globally unique.
CREATE TABLE server_identity(singleton bigint PRIMARY KEY CHECK(singleton=1),server_id text UNIQUE NOT NULL);
CREATE TABLE credentials(credential_id text PRIMARY KEY,public_key bytea NOT NULL CHECK(octet_length(public_key)=32),
 actor_id text NOT NULL,actor_name text NOT NULL,installation_id text NOT NULL,installation_name text NOT NULL,
 revoked bigint NOT NULL CHECK(revoked IN (0,1)));
CREATE TABLE replay_nonces(credential_id text REFERENCES credentials,nonce text,expires bigint NOT NULL,PRIMARY KEY(credential_id,nonce));
CREATE INDEX nonce_expiry ON replay_nonces(expires);
CREATE TABLE admin_events(event_id bigint PRIMARY KEY,operation text NOT NULL,credential_id text,os_actor text,identity_json text,recorded_at text NOT NULL);
CREATE TABLE project(project_id text PRIMARY KEY,rules_markdown bytea NOT NULL,rules_version bigint NOT NULL,next_task_number bigint NOT NULL,project_key text UNIQUE);
-- Unpublished project IDs also own durable refusals. Only projects is the public catalogue.
CREATE TABLE projects(project_id text PRIMARY KEY REFERENCES project,name text NOT NULL);
CREATE TABLE tasks(project_id text REFERENCES project,id bigint,title text NOT NULL,body bytea NOT NULL,status text NOT NULL,
 version bigint NOT NULL CHECK(version>0),created_ms bigint NOT NULL,updated_ms bigint NOT NULL,priority text NOT NULL,PRIMARY KEY(project_id,id));
COMMENT ON COLUMN tasks.body IS 'UTF-8 bytes; legacy bodies may contain embedded NUL';
COMMENT ON COLUMN project.rules_markdown IS 'UTF-8 bytes; preserves embedded NUL';
CREATE TABLE dependencies(project_id text,task_id bigint,depends_on_id bigint,PRIMARY KEY(project_id,task_id,depends_on_id),
 FOREIGN KEY(project_id,task_id) REFERENCES tasks,FOREIGN KEY(project_id,depends_on_id) REFERENCES tasks);
CREATE TABLE task_labels(project_id text,task_id bigint,label text,PRIMARY KEY(project_id,task_id,label),FOREIGN KEY(project_id,task_id) REFERENCES tasks);
CREATE INDEX decision_labels ON task_labels(project_id,task_id) WHERE label='needs-human';
CREATE TABLE events(project_id text REFERENCES project,event_id bigint,task_id bigint,entity_type text NOT NULL,operation text NOT NULL,
 resulting_version bigint NOT NULL,created_ms bigint NOT NULL,snapshot_json text NOT NULL,attribution_json text,
 PRIMARY KEY(project_id,event_id),FOREIGN KEY(project_id,task_id) REFERENCES tasks);
CREATE INDEX recent_events ON events(created_ms DESC,project_id,event_id DESC);
CREATE INDEX task_events ON events(project_id,task_id,event_id);
CREATE TABLE metadata_events(project_id text REFERENCES project,event_id bigint,operation text NOT NULL,created_ms bigint NOT NULL,
 snapshot_json text NOT NULL,attribution_json text NOT NULL,PRIMARY KEY(project_id,event_id));
CREATE TABLE imports(project_id text REFERENCES project,input_sha256 text,source_name text NOT NULL,original_source bytea NOT NULL,
 report_json text NOT NULL,imported_ms bigint NOT NULL,PRIMARY KEY(project_id,input_sha256));
CREATE TABLE mutation_receipts(project_id text REFERENCES project,request_id text,actor_id text NOT NULL,installation_id text NOT NULL,
 route text NOT NULL,payload_sha256 text NOT NULL,status bigint NOT NULL,response_json text NOT NULL,PRIMARY KEY(project_id,request_id));
CREATE TABLE attachment_blobs(project_id text REFERENCES project,blob_id bigint,content_sha256 text NOT NULL,original_size bigint NOT NULL,
 codec text NOT NULL,stored_size bigint NOT NULL,created_ms bigint NOT NULL,envelope bytea NOT NULL CHECK(octet_length(envelope)=stored_size),
 PRIMARY KEY(project_id,blob_id),UNIQUE(project_id,content_sha256));
CREATE TABLE task_attachments(project_id text,attachment_id bigint,task_id bigint NOT NULL,blob_id bigint NOT NULL,name text NOT NULL,
 kind text NOT NULL,media_type text NOT NULL,added_event_id bigint NOT NULL,added_ms bigint NOT NULL,detached_event_id bigint,detached_ms bigint,
 PRIMARY KEY(project_id,attachment_id), FOREIGN KEY(project_id,task_id) REFERENCES tasks,FOREIGN KEY(project_id,blob_id) REFERENCES attachment_blobs,
 FOREIGN KEY(project_id,added_event_id) REFERENCES events,FOREIGN KEY(project_id,detached_event_id) REFERENCES events);
CREATE TABLE links(id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,project_id text NOT NULL,task_id bigint NOT NULL,
 kind text NOT NULL CHECK(kind IN ('relates','issue','evidence')),other_project text,other_task bigint,url text,
 FOREIGN KEY(project_id,task_id) REFERENCES tasks,FOREIGN KEY(other_project,other_task) REFERENCES tasks,
 CHECK((kind='relates' AND other_project IS NOT NULL AND other_task IS NOT NULL AND url IS NULL AND (project_id,task_id)<(other_project,other_task))
 OR (kind IN ('issue','evidence') AND other_project IS NULL AND other_task IS NULL AND url IS NOT NULL)),
 UNIQUE NULLS NOT DISTINCT(project_id,task_id,kind,other_project,other_task,url));
CREATE INDEX inbound_links ON links(other_project,other_task);
CREATE TABLE link_receipts(request_id text PRIMARY KEY,actor_id text NOT NULL,installation_id text NOT NULL,route text NOT NULL,
 payload_sha256 text NOT NULL,status bigint NOT NULL,response_json text NOT NULL,recorded_at timestamptz NOT NULL DEFAULT now());
CREATE FUNCTION reject_edit() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'immutable ledger record'; END $$;
DO $$ DECLARE t text; BEGIN
 FOREACH t IN ARRAY ARRAY['events','admin_events','metadata_events','imports','mutation_receipts','link_receipts','attachment_blobs'] LOOP
 EXECUTE format('CREATE TRIGGER immutable BEFORE UPDATE OR DELETE ON %I FOR EACH ROW EXECUTE FUNCTION reject_edit()',t);
 END LOOP;
END $$;
CREATE VIEW directory AS
 SELECT p.project_id,c.name,p.project_key,
 COALESCE(a.state->>'archived_at_ms' IS NOT NULL AND (a.state->>'task_event_watermark')::bigint >=
 (SELECT COALESCE(max(event_id),0) FROM events e WHERE e.project_id=p.project_id),false) AS archived
 FROM project p JOIN projects c USING(project_id)
 LEFT JOIN LATERAL (SELECT snapshot_json::json AS state FROM metadata_events m
 WHERE m.project_id=p.project_id AND operation='viewer-archive' ORDER BY event_id DESC LIMIT 1) a ON true;
