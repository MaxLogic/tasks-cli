//! Release comparison on synthetic PostgreSQL data. See docs/postgresql.md.
#[path = "../tests/support/pg.rs"]
mod pg;
#[path = "../tests/support/process.rs"]
#[allow(dead_code)]
mod process;
#[path = "../tests/support/temp.rs"]
mod temp;

use ed25519_dalek::SigningKey;
use http::{Method, Uri};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Child, Stdio},
    sync::Barrier,
    thread,
    time::{Duration, Instant},
};
use tasks_cli::{
    attachment::{envelope, frame, Limits},
    markdown::sha256,
    remote::{
        export,
        signing::{is_mutation, is_upload, SigningIdentity},
    },
};
use uuid::Uuid;

const MIB: usize = 1024 * 1024;
type Digests = BTreeMap<String, String>;

fn project(n: usize) -> String {
    format!("10000000-0000-4000-8000-{n:012}")
}

fn binary(seed: u64, size: usize) -> envelope::ValidatedEnvelope {
    // Deterministic incompressible test payload, outside the timed interval.
    let mut bytes = vec![0; size];
    let mut state = seed;
    for chunk in bytes.as_chunks_mut::<8>().0 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        chunk.copy_from_slice(&state.to_le_bytes());
    }
    bytes[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    envelope::encode(&bytes[..], "fixture.png", &Limits::PRODUCTION).unwrap()
}

fn seed(db: &mut postgres::Client) -> SigningIdentity {
    let signer = SigningIdentity {
        credential_id: Uuid::parse_str("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee").unwrap(),
        server_id: Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap(),
        key: SigningKey::from_bytes(&[41; 32]),
    };
    let mut tx = db.transaction().unwrap();
    tx.batch_execute(include_str!("../src/server/postgres.sql"))
        .unwrap();
    tx.batch_execute(include_str!("postgres/fixture.sql"))
        .unwrap();
    tx.execute(
        "INSERT INTO credentials VALUES ($1,$2,'fixture','Fixture',
                '99999999-8888-4777-8666-555555555555','test',0)",
        &[
            &signer.credential_id.to_string(),
            &&signer.key.verifying_key().to_bytes()[..],
        ],
    )
    .unwrap();
    let insert = tx
        .prepare("INSERT INTO attachment_blobs VALUES ($1,1,$2,$3,'raw',$4,1770000004001,$5)")
        .unwrap();
    for n in 1..=30 {
        let size = if n == 30 { 19 * MIB } else { 2 * MIB };
        let data = binary(n as u64, size);
        assert_eq!(data.codec().as_str(), "raw");
        tx.execute(
            &insert,
            &[
                &project(n),
                &data.sha256(),
                &(size as i64),
                &(data.bytes().len() as i64),
                &data.bytes(),
            ],
        )
        .unwrap();
    }
    tx.batch_execute(
        "INSERT INTO task_attachments SELECT project_id,1,1,1,'fixture.png','image','image/png',
                      4,1770000004001,NULL,NULL FROM attachment_blobs",
    )
    .unwrap();
    tx.commit().unwrap();
    signer
}

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        self.0.wait().unwrap();
    }
}

fn bytes_under(path: &Path) -> u64 {
    fs::read_dir(path)
        .unwrap()
        .map(|e| {
            let entry = e.unwrap();
            let info = entry.metadata().unwrap();
            if info.is_dir() {
                bytes_under(&entry.path())
            } else {
                info.len()
            }
        })
        .sum()
}

fn resources(stage: &str, pid: u32, root: &Path, db: &mut postgres::Client) {
    let rss = fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let fields = rss
        .lines()
        .filter(|s| {
            ["VmRSS:", "RssAnon:", "RssFile:", "RssShmem:", "VmHWM:"]
                .iter()
                .any(|key| s.starts_with(key))
        })
        .collect::<Vec<_>>()
        .join(" ");
    let sizes = db.query_one(
        "SELECT sum(pg_total_relation_size(oid))::bigint,
                coalesce(sum(pg_total_relation_size(oid)) FILTER (WHERE relname='task_search'),0)::bigint
         FROM pg_class WHERE relnamespace=current_schema()::regnamespace AND relkind='r'", &[]).unwrap();
    println!(
        "{stage}: data_bytes={} pg_bytes={} search_bytes={} {fields}",
        bytes_under(root),
        sizes.get::<_, i64>(0),
        sizes.get::<_, i64>(1)
    );
}

struct Client {
    http: reqwest::blocking::Client,
    address: std::net::SocketAddr,
    signer: SigningIdentity,
}

impl Client {
    fn request(&self, method: Method, path: &str, body: Vec<u8>) -> (Duration, Vec<u8>) {
        let uri: Uri = path.parse().unwrap();
        let start = Instant::now();
        let id = is_mutation(&method, &uri).then(Uuid::new_v4);
        let kind = if is_upload(&method, &uri) {
            "application/octet-stream"
        } else {
            "application/json"
        };
        let headers = self
            .signer
            .sign_now_with_content_type(&method, &uri, &body, id, kind)
            .unwrap();
        let response = self
            .http
            .request(method, format!("http://{}{path}", self.address))
            .headers(headers)
            .body(body)
            .send()
            .unwrap();
        let status = response.status();
        let bytes = response.bytes().unwrap();
        let elapsed = start.elapsed();
        assert_eq!(
            status,
            200,
            "{path} {}",
            String::from_utf8_lossy(&bytes[..bytes.len().min(512)])
        );
        if let Some(id) = id {
            let response: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(response["receipt"]["request_id"], id.to_string());
        }
        (elapsed, bytes.to_vec())
    }

    fn json(&self, method: Method, path: &str, payload: &Value) -> (Duration, Value) {
        let body = if payload.is_null() {
            Vec::new()
        } else {
            serde_json::to_vec(payload).unwrap()
        };
        let (time, bytes) = self.request(method, path, body);
        (time, serde_json::from_slice(&bytes).unwrap())
    }
}

fn report(name: &str, mut times: Vec<Duration>) {
    times.sort_unstable();
    let ms = |p: usize| times[(p * times.len()).div_ceil(100) - 1].as_secs_f64() * 1000.;
    println!(
        "{name} n={} p50_ms={:.3} p95_ms={:.3} max_ms={:.3}",
        times.len(),
        ms(50),
        ms(95),
        ms(100)
    );
}

fn reads(client: &Client) -> Digests {
    let id = project(1);
    let query = format!("/v1/projects/{id}/query");
    let mut hashes = Digests::new();
    for (name, path, payload) in [
        ("info", "/v1/info", Value::Null),
        ("directory", "/v1/directory", Value::Null),
        ("projects", "/v1/projects?limit=100", Value::Null),
        ("report", "/v1/report?hours=24&limit=50", Value::Null),
        ("links", "/v1/links/PRJ01-001", Value::Null),
        (
            "viewer_projects",
            "/v1/viewer/projects",
            json!({"request":{"state":"all","sort":"name","direction":"asc","offset":0,"limit":100},"root_matches":[]}),
        ),
        ("list", &query, json!({"operation":"list","limit":20})),
        ("show", &query, json!({"operation":"show","ids":["1"]})),
        (
            "show_20",
            &query,
            json!({"operation":"show","ids":(1..=20).map(|i|i.to_string()).collect::<Vec<_>>(),"rules":true}),
        ),
        (
            "viewer_tasks",
            &query,
            json!({"operation":"viewer_tasks","request":{"scope":"all","limit":100,"offset":0}}),
        ),
        (
            "literal",
            &query,
            json!({"operation":"search","text":"needle %_"}),
        ),
        (
            "ranked",
            &query,
            json!({"operation":"search","text":"PostgreSQL latency","ranked":true}),
        ),
        ("history", &query, json!({"operation":"history","id":"1"})),
        (
            "history_event",
            &query,
            json!({"operation":"history","id":"1","event":4}),
        ),
        (
            "project_history",
            &query,
            json!({"operation":"project_history"}),
        ),
        (
            "titles_50",
            &query,
            json!({"operation":"titles","references":(1..=50).map(|i|format!("PRJ{i:02}-001")).collect::<Vec<_>>()}),
        ),
        (
            "attachments",
            &query,
            json!({"operation":"attachments","id":"1"}),
        ),
    ] {
        let method = if payload.is_null() {
            Method::GET
        } else {
            Method::POST
        };
        let mut times = Vec::new();
        for i in 0..35 {
            let (time, mut response) = client.json(method.clone(), path, &payload);
            if i >= 5 {
                times.push(time);
            }
            if name.starts_with("viewer_") {
                assert_eq!(
                    serde_json::from_str::<Value>(response["text"].as_str().unwrap()).unwrap(),
                    response["output"]
                );
                response.as_object_mut().unwrap().remove("text");
                let data = &mut response["output"]["data"];
                assert!(data["snapshot"].as_str().is_some_and(|s| !s.is_empty()));
                data["snapshot"] = Value::Null;
                if name == "viewer_projects" {
                    for item in data["items"].as_array_mut().unwrap() {
                        item["sampled_at_ms"] = Value::Null;
                    }
                }
            }
            let digest = sha256(&serde_json::to_vec(&response).unwrap());
            if let Some(old) = hashes.insert(name.to_owned(), digest.clone()) {
                assert_eq!(old, digest, "unstable {name}");
            }
        }
        report(name, times);
    }
    let expected = binary(1, 2 * MIB);
    for (name, path) in [
        (
            "download",
            format!("/v1/projects/{id}/tasks/1/attachments/1"),
        ),
        ("export", format!("/v1/projects/{id}/export")),
    ] {
        let mut times = Vec::new();
        for i in 0..22 {
            let (time, body) = client.request(Method::GET, &path, vec![]);
            if i >= 2 {
                times.push(time);
            }
            let digest = if name == "export" {
                let mut md = Vec::new();
                let summary =
                    export::consume(&mut body.as_slice(), &mut md, id.parse().unwrap()).unwrap();
                assert_eq!(summary.task_count, 100);
                // The historical server gave different recovery instructions.
                let mut text = String::from_utf8(md).unwrap();
                let notice = text.lines().nth(2).unwrap();
                assert!(notice.starts_with("> Snapshot export"));
                text.replace_range(
                    text.find(notice).unwrap()..text.find(notice).unwrap() + notice.len(),
                    "",
                );
                sha256(text.as_bytes())
            } else {
                let (_, bytes) = frame::parse_download(&body, id.parse().unwrap(), 1, 1).unwrap();
                assert_eq!(sha256(bytes), sha256(expected.bytes()));
                sha256(&body)
            };
            if let Some(old) = hashes.insert(name.to_owned(), digest.clone()) {
                assert_eq!(old, digest);
            }
        }
        report(name, times);
    }
    hashes
}

fn writes(client: &Client) {
    let path = format!("/v1/projects/{}/tasks", project(2));
    let mut times = Vec::new();
    for i in 0..25 {
        let (time,r)=client.json(Method::POST,&path,&json!({"title":format!("New task {i}"),"body":"Test body\n".repeat(80),"status":"todo"}));
        assert_eq!(r["output"]["data"]["id"], 101 + i);
        if i >= 5 {
            times.push(time);
        }
    }
    report("create", times);
    let mut times = Vec::new();
    for version in 1..=55 {
        let (time, r) = client.json(
            Method::PATCH,
            &format!("{path}/101"),
            &json!({"task_ref":"PRJ02-101","expect_version":version,
            "changes":{"title":format!("Edited {version}"),"body":"Changed\n".repeat(100)}}),
        );
        assert_eq!(r["output"]["data"]["version"], version + 1);
        if version > 5 {
            times.push(time);
        }
    }
    report("update", times);
    let mut times = Vec::new();
    for id in 102..107 {
        let data = binary(id, MIB);
        let upload = frame::upload(
            &frame::UploadMetadata {
                format: 1,
                task_ref: id.to_string(),
                expect_version: 1,
                attribution: Default::default(),
                items: vec![frame::UploadItem {
                    name: "test.png".into(),
                    original_size: data.original_size(),
                    original_sha256: data.sha256().to_owned(),
                    stored_size: data.bytes().len() as u64,
                }],
            },
            &[data.bytes()],
        )
        .unwrap();
        let attachments = format!("{path}/{id}/attachments");
        let (time, body) = client.request(Method::POST, &attachments, upload);
        times.push(time);
        let response: Value = serde_json::from_slice(&body).unwrap();
        let aid = response["output"]["data"]["attachments"][0]["id"]
            .as_u64()
            .unwrap();
        let (_, body) = client.request(Method::GET, &format!("{attachments}/{aid}"), vec![]);
        let (_, actual) =
            frame::parse_download(&body, project(2).parse().unwrap(), id, aid).unwrap();
        assert_eq!(sha256(actual), sha256(data.bytes()));
    }
    report("upload_1MiB", times);
}

fn worker(client: &Client, n: usize, ready: &Barrier) -> Vec<Duration> {
    let pid = project(n);
    let name = format!("PRJ{n}");
    let query = format!("/v1/projects/{pid}/query");
    let tasks = format!("/v1/projects/{pid}/tasks");
    let mut times = Vec::new();
    ready.wait();
    for round in 0..6 {
        let create =
            json!({"title":format!("{name} new {round}"), "body":"concurrent", "status":"todo"});
        let (time, response) = client.json(Method::POST, &tasks, &create);
        times.push(time);
        assert_eq!(response["output"]["project_id"], pid);
        assert_eq!(response["output"]["data"]["id"], 101 + round);
        let (time, directory) = client.json(Method::GET, "/v1/directory", &Value::Null);
        times.push(time);
        assert_eq!(
            directory["output"]["data"]["items"]
                .as_array()
                .unwrap()
                .len(),
            50
        );
        for (limit, request) in [
            (20, json!({"operation":"list","limit":20})),
            (1, json!({"operation":"show","ids":["1"]})),
            (
                50,
                json!({"operation":"viewer_tasks","request":{"scope":"open","limit":50}}),
            ),
        ] {
            let (time, response) = client.json(Method::POST, &query, &request);
            times.push(time);
            assert_eq!(response["output"]["project_id"], pid);
            let data = &response["output"]["data"];
            if limit == 1 {
                assert_eq!(data["title"], format!("{name} task 1"));
            } else {
                let items = data["items"].as_array().unwrap();
                assert!(!items.is_empty() && items.len() <= limit);
                for item in items {
                    assert!(item["title"].as_str().unwrap().starts_with(&name));
                }
            }
        }
    }
    times
}

fn mixed(client: &Client) {
    let ready = &Barrier::new(9);
    thread::scope(|scope| {
        let workers = (11..=18)
            .map(|n| scope.spawn(move || worker(client, n, ready)))
            .collect::<Vec<_>>();
        let start = Instant::now();
        ready.wait();
        let samples = workers
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(samples.len(), 240);
        println!("mixed_rps={:.1}", 240. / start.elapsed().as_secs_f64());
        report("mixed", samples);
    });
}

// Start seven small requests while a large read occupies the eighth slot.
// Check every response, including the predecessor across the history cursor.
fn overlap(client: &Client, download: bool) {
    let large = project(30);
    let list_url = format!("/v1/projects/{}/query", project(1));
    let mut heavy = Vec::new();
    let mut lists = Vec::new();
    let expected = download.then(|| binary(30, 19 * MIB));
    let repeat = download && std::env::args().any(|arg| arg == "--repeat-downloads");
    for _ in 0..if repeat { 100 } else { 5 } {
        thread::scope(|scope| {
            let slow = scope.spawn(|| {
                if let Some(data) = &expected {
                    let path = format!(
                        "/v1/projects/{large}/tasks/1/attachments/1?context=1&task_ref=PRJ30-001"
                    );
                    let (time, body) = client.request(Method::GET, &path, vec![]);
                    let (_, bytes) =
                        frame::parse_download(&body, large.parse().unwrap(), 1, 1).unwrap();
                    assert!(bytes == data.bytes(), "changed attachment bytes");
                    time
                } else {
                    let (time, page) = client.json(
                        Method::POST,
                        &format!("/v1/projects/{large}/query"),
                        &json!({"operation":"history","id":"1","after":4,"limit":100}),
                    );
                    let items = page["output"]["data"]["items"].as_array().unwrap();
                    assert_eq!(items.len(), 100);
                    for (n, item) in items.iter().enumerate() {
                        assert_eq!(item["event_id"], 401 + n);
                        assert_eq!(item["changed_fields"], json!(["body"]));
                        assert!(item.get("snapshot").is_none());
                    }
                    time
                }
            });
            thread::sleep(Duration::from_millis(35));
            let readers = (0..7)
                .map(|_| {
                    scope.spawn(|| {
                        let (time, page) = client.json(
                            Method::POST,
                            &list_url,
                            &json!({"operation":"list","limit":10}),
                        );
                        let items = page["output"]["data"]["items"].as_array().unwrap();
                        assert_eq!(items.len(), 10);
                        assert!(items
                            .iter()
                            .all(|task| task["title"].as_str().unwrap().starts_with("PRJ01 ")));
                        time
                    })
                })
                .collect::<Vec<_>>();
            heavy.push(slow.join().unwrap());
            lists.extend(readers.into_iter().map(|worker| worker.join().unwrap()));
        });
    }
    let name = if download {
        "download_19MiB"
    } else {
        "history_100MiB"
    };
    report(name, heavy);
    report(&format!("list_during_{name}"), lists);
}

fn run(binary: &Path, reference: bool) -> Digests {
    let tmp = temp::TempDir::new();
    let (mut schema, cfg) = pg::test_schema(tmp.path());
    let db = &mut schema.0;
    let settings=db.query_one("SELECT current_setting('server_version_num')::int,
        current_setting('fsync'),current_setting('synchronous_commit'),current_setting('full_page_writes')",&[]).unwrap();
    assert_eq!(settings.get::<_, i32>(0) / 10000, 19);
    for column in 1..4 {
        assert_eq!(settings.get::<_, &str>(column), "on");
    }
    let signer = seed(db);
    let root = tmp.path().join("data");
    fs::create_dir(&root).unwrap();
    let mut command = process::command(binary);
    command
        .env("TASKS_PG_CONFIG", &cfg)
        .env("TASKS_NO_SENTRY", "1")
        .current_dir(tmp.path());
    if reference {
        command.arg("--data-root").arg(&root);
    } else {
        let start = Instant::now();
        let status = process::command(binary)
            .env("TASKS_PG_CONFIG", &cfg)
            .env("TASKS_NO_SENTRY", "1")
            .current_dir(tmp.path())
            .args(["admin", "migrate"])
            .status()
            .unwrap();
        assert!(status.success());
        println!("migration_ms={}", start.elapsed().as_millis());
    }
    let address = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let start = Instant::now();
    let mut server = Server(
        command
            .args(["serve", "--listen", &address.to_string()])
            .stdout(Stdio::null())
            .stderr(fs::File::create(tmp.path().join("server.log")).unwrap())
            .spawn()
            .unwrap(),
    );
    while TcpStream::connect(address).is_err() {
        assert!(
            server.0.try_wait().unwrap().is_none(),
            "server startup failed: {}",
            fs::read_to_string(tmp.path().join("server.log")).unwrap()
        );
        assert!(start.elapsed() < Duration::from_secs(60));
        thread::sleep(Duration::from_millis(2));
    }
    println!("ready_ms={:.1}", start.elapsed().as_secs_f64() * 1000.);
    let client = Client {
        signer,
        address,
        http: reqwest::blocking::Client::builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap(),
    };
    client.request(Method::GET, "/v1/info", vec![]);
    resources("boot", server.0.id(), &root, db);
    let hashes = reads(&client);
    writes(&client);
    mixed(&client);
    resources("after", server.0.id(), &root, db);
    assert!(reference || bytes_under(&root) == 0);
    // Verify one committed event and receipt per mutation, even across eight writers.
    let totals = db
        .query_one(
            "SELECT (SELECT count(*) FROM tasks),(SELECT count(*) FROM events),
       (SELECT count(*) FROM mutation_receipts),(SELECT count(*) FROM attachment_blobs)",
            &[],
        )
        .unwrap();
    assert_eq!(
        (0..4).map(|c| totals.get::<_, i64>(c)).collect::<Vec<_>>(),
        [5073, 20233, 5133, 35]
    );
    overlap(&client, true);
    resources("download", server.0.id(), &root, db);
    overlap(&client, false);
    resources("history", server.0.id(), &root, db);
    assert!(reference || bytes_under(&root) == 0);
    hashes
}

fn main() {
    if !std::env::args().any(|arg| arg == "--bench") {
        return;
    }
    let reference = std::env::var_os("TASKS_BENCH_REFERENCE").map(|path| {
        println!("reference");
        run(&fs::canonicalize(path).unwrap(), true)
    });
    println!("candidate");
    let results = run(Path::new(env!("CARGO_BIN_EXE_tasks-server")), false);
    assert_eq!(results.len(), 19);
    if let Some(reference) = reference {
        assert_eq!(results, reference, "changed read results");
        println!("19 response checks matched");
    }
}
