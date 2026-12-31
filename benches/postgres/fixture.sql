-- Unversioned authority, identical on both sides of the comparison. Nothing
-- here depends on the system clock, database name or the random test schema.
INSERT INTO server_identity VALUES (1, '11111111-2222-4333-8444-555555555555');
INSERT INTO admin_events VALUES (1,'initialize',NULL,'fixture',NULL,'2026-02-02T00:00:00Z');
INSERT INTO project
SELECT ('10000000-0000-4000-8000-' || lpad(i::text,12,'0')), convert_to(repeat('Rule detail. ',50),'UTF8'),
       1,101,'PRJ'||lpad(i::text,2,'0')
FROM generate_series(1,50) i;
INSERT INTO projects SELECT project_id,'Project '||project_key FROM project;
INSERT INTO tasks
SELECT project_id, i, project_key||' task '||i,
       convert_to(project_key||' '||i||' '||repeat('PostgreSQL latency and concurrent task updates. ',42)
                   ||CASE WHEN i=25 THEN ' needle %_ Źródło' ELSE '' END,'UTF8'),
       (ARRAY['draft','todo','in-progress','to-verify','blocked','done','cancelled'])[1+i%7],
       4,1770000000000+i,1770000004000+i,'P'||(i%4)
FROM project CROSS JOIN generate_series(1,100) i;
INSERT INTO task_labels SELECT project_id,id,CASE WHEN id%15=0 THEN 'needs-human' ELSE 'work' END FROM tasks;
INSERT INTO dependencies SELECT project_id,id,id-2 FROM tasks WHERE id%4=0;
INSERT INTO events
SELECT project_id,4*(id-1)+v,id,'task',CASE WHEN v=1 THEN 'create' ELSE 'update' END,v,created_ms+v*1000,
       json_build_object('id',id,'title',title,'body',convert_from(body,'UTF8'),'version',v,
                         'status',status,'priority',priority,'labels',ARRAY[CASE WHEN id%15=0 THEN 'needs-human' ELSE 'work' END],
                         'deps',CASE WHEN id%4=0 THEN ARRAY[id-2] ELSE '{}'::bigint[] END,'attachments','[]'::json)::text,NULL
FROM tasks CROSS JOIN generate_series(1,4) v;
-- A separate busy project for the two overlap probes. Each revision has
-- a different 1 MiB body. Its attachment is seeded by the Rust driver.
UPDATE tasks SET version=104, updated_ms=1770000104001,
       body=convert_to(rpad('104',1048576,'text '),'UTF8')
WHERE project_id='10000000-0000-4000-8000-000000000030' AND id=1;
INSERT INTO events
SELECT project_id,396+v,id,'task','update',v,created_ms+v*1000,
       json_build_object('id',id,'title',title,'body',rpad(v::text,1048576,'text '),'version',v,
                         'status',status,'priority',priority,'labels',ARRAY['work'],
                         'deps','[]'::json,'attachments','[]'::json)::text,NULL
FROM tasks CROSS JOIN generate_series(5,104) v
WHERE project_id='10000000-0000-4000-8000-000000000030' AND id=1;
INSERT INTO metadata_events
SELECT project_id,1,'create',1770000000000,row_to_json(p)::text,
       json_build_object('schema_version',1,'request_id',md5(project_id)::uuid,'actor_id','fixture',
                         'actor_authority','credential','harness','cli','context_source','{}'::json)::text
FROM projects p;
INSERT INTO mutation_receipts
SELECT project_id,md5(project_id||id)::uuid::text,'fixture','99999999-8888-4777-8666-555555555555',
       'POST /v1/projects/'||project_id||'/tasks',encode(sha256(body),'hex'),200,
       json_build_object('id',id,'title',title,'body',convert_from(body,'UTF8'))::text FROM tasks;
INSERT INTO links(project_id,task_id,kind,other_project,other_task)
SELECT a.project_id,i,'relates',b.project_id,i FROM project a JOIN project b
ON right(a.project_key,2)::int+25=right(b.project_key,2)::int CROSS JOIN generate_series(1,8) i;
ANALYZE tasks;
ANALYZE dependencies;
ANALYZE task_labels;
ANALYZE events;
