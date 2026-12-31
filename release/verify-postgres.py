"""Exercise a release CLI and a read-only server image against an isolated PostgreSQL 19 restore."""

import argparse
from contextlib import contextmanager, ExitStack
import http.client
import http.server
import json
import os
from pathlib import Path
import secrets
import ssl
import subprocess
import tempfile
import threading
import time

POSTGRES = "postgres:19-alpine"
HOST = "127.0.0.1"


def docker(*args, **kwargs):
    return subprocess.check_output(
        ["docker", "--context", "default", *args], text=True, timeout=120, **kwargs
    ).strip()


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


class Gateway(http.server.BaseHTTPRequestHandler):
    """Forward signed requests unchanged, dropping one committed reply on purpose."""

    def log_message(self, *_):
        pass

    def forward(self):
        upstream = http.client.HTTPConnection(HOST, self.server.port, timeout=15)
        try:
            body = self.rfile.read(int(self.headers.get("content-length", 0)))
            upstream.request(self.command, self.path, body, dict(self.headers.items()))
            response = upstream.getresponse()
            data = response.read()
            if self.server.lose_reply and self.command == "PATCH" and response.status == 200:
                self.server.lose_reply = False
                return
            self.send_response(response.status)
            for key, value in response.getheaders():
                if key.lower() not in ("transfer-encoding", "connection", "content-length", "date", "server"):
                    self.send_header(key, value)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
        finally:
            upstream.close()

    do_GET = do_POST = do_PATCH = forward


@contextmanager
def gateway(root):
    def openssl(*args):
        subprocess.run(["openssl", *args], cwd=root, check=True, timeout=30, stderr=subprocess.DEVNULL)

    openssl("req", "-new", "-newkey", "rsa:2048", "-x509", "-days", "1", "-nodes", "-subj",
            "/CN=Tasks test CA", "-keyout", "ca.key", "-out", "ca.pem",
            "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    openssl("req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=127.0.0.1",
            "-keyout", "server.key", "-out", "server.csr")
    (root / "ext").write_text("basicConstraints=critical,CA:FALSE\nsubjectAltName=IP:127.0.0.1\n"
                              "extendedKeyUsage=serverAuth\n", encoding="ascii")
    openssl("x509", "-req", "-in", "server.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-CAcreateserial", "-out", "server.crt", "-days", "1", "-extfile", "ext")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(root / "server.crt", root / "server.key")
    with http.server.HTTPServer((HOST, 0), Gateway) as proxy:
        proxy.socket = context.wrap_socket(proxy.socket, server_side=True)
        proxy.lose_reply = False
        worker = threading.Thread(target=proxy.serve_forever)
        worker.start()
        try:
            yield proxy
        finally:
            proxy.shutdown()
            worker.join()


@contextmanager
def serve(args, proxy):
    service = docker("run", "-d", "-p", f"{HOST}::8080", *args)
    try:
        proxy.port = int(docker("port", service, "8080/tcp").rsplit(":", 1)[1])
        for _ in range(60):
            conn = http.client.HTTPConnection(HOST, proxy.port, timeout=1)
            try:
                conn.request("GET", "/v1/info")
                check(conn.getresponse().status == 401, "server accepted an unsigned request")
                break
            except OSError:
                time.sleep(0.25)
            finally:
                conn.close()
        else:
            raise RuntimeError("server failed to start")
        info = json.loads(docker("inspect", service))[0]
        check(info["Config"]["User"] == "10001:10001" and info["HostConfig"]["ReadonlyRootfs"],
              "expected a non-root service with a read-only filesystem")
        check(all(m["Destination"] != "/data" for m in info["Mounts"]), "unexpected data mount")
        docker("exec", service, "test", "!", "-e", "/data")
        for cmd in (["ldd", "/usr/local/bin/tasks-server"], ["dpkg-query", "-W"]):
            check("sqlite" not in docker("exec", service, *cmd).lower(), "unexpected legacy library")
        before = docker("diff", service)
        yield
        check(docker("diff", service) == before, "the running server wrote to its container")
    finally:
        docker("stop", service)


def verify(cli, image, root, stack):
    name = "tasks-restore-" + secrets.token_hex(8)
    network = docker("network", "create", name)
    stack.callback(docker, "network", "rm", network)
    db = docker("run", "--rm", "-d", "--network", network, "--network-alias", "db",
                "--tmpfs", "/var/lib/postgresql:rw,size=512m", "-e", "POSTGRES_PASSWORD", POSTGRES,
                env=dict(os.environ, POSTGRES_PASSWORD=secrets.token_hex(24)))
    stack.callback(docker, "stop", db)
    for _ in range(60):
        try:
            docker("exec", db, "pg_isready", "-qh", HOST, "-U", "postgres")
            break
        except subprocess.CalledProcessError:
            time.sleep(1)
    else:
        raise RuntimeError("database failed to start")
    password = secrets.token_hex(24)
    docker("exec", "-i", "-e", "APP_PASSWORD", db, "psql", "-X", "-v", "ON_ERROR_STOP=1", "-U", "postgres",
           env=dict(os.environ, APP_PASSWORD=password), input=r"""\getenv pass APP_PASSWORD
CREATE ROLE tasks LOGIN PASSWORD :'pass';
CREATE DATABASE original OWNER tasks;
CREATE DATABASE restored OWNER tasks;
REVOKE ALL ON DATABASE original, restored FROM PUBLIC;
""")
    volume = docker("volume", "create", name)
    stack.callback(docker, "volume", "rm", volume)
    mount = f"type=volume,src={volume},dst=/secrets"

    def secret(filename, contents):
        docker("run", "--rm", "--network", "none", "--mount", mount, "-i", POSTGRES, "sh", "-ec",
               'umask 077; cat > "$1"; chown 10001:10001 "$1"; chmod 0400 "$1"', "sh", filename, input=contents)

    def server(database):
        config = f"/secrets/{database}.conf"
        secret(config, f"host=db dbname={database} user=tasks password={password} connect_timeout=3\n")
        return ["--rm", "--network", network, "--read-only", "--cap-drop=ALL", "-e", "TASKS_NO_SENTRY=1",
                "-e", f"TASKS_PG_CONFIG={config}", "--mount", mount + ",readonly", image]

    def admin(args, *operation):
        return json.loads(docker("run", *args, "admin", *operation))

    client = root / "client"
    client.mkdir()
    key = client / "keys"

    def call(*args, lost=False):
        result = subprocess.run([cli, "--format", "json", "--data-root", client, *args], cwd=root,
                                capture_output=True, timeout=45, env=dict(os.environ, TASKS_NO_SENTRY="1",
                                                                        TASKS_CLIENT_DIR=str(key)))
        if lost:
            error = json.loads(result.stderr)["error"]
            check(result.returncode == 5 and error["code"] == "unknown_write_outcome", "expected a lost reply")
            return error["request_id"]
        check(result.returncode == 0, f"{args[0]} failed: {result.stderr[:400]!r}")
        return json.loads(result.stdout)

    original = server("original")
    identity = admin(original, "init")["server_id"]
    registration = call("remote", "keygen", "--directory", key)
    registration.update(installation_name="fixture", actor_id="fixture", actor_name="Fixture")
    secret("/secrets/public.json", json.dumps(registration))
    enrolled = admin(original, "register", "--registration-file", "/secrets/public.json")
    proxy = stack.enter_context(gateway(root))
    with serve(original, proxy):
        call("remote", "configure", "--server-url", f"https://{HOST}:{proxy.server_port}",
             "--server-id", identity, "--credential-id", enrolled["credential_id"],
             "--credential-file", key / "signing-key.pem", "--private-ca", root / "ca.pem")
        workspace = root / "project"
        workspace.mkdir()
        project = call("init", "--root", workspace, "--key", "FIX")["project_id"]

        def task(*args, **kwargs):
            return call("--project", project, *args, **kwargs)

        body = root / "body.md"
        body.write_bytes("Original body \0Ω".encode())
        task("create", "--title", "Backup", "--body-file", body)
        source = root / "fixture.bin"
        source.write_bytes(bytes(range(256)) * 1024)
        task("attachment", "add", "FIX-1", "--expect-version", "1", "--file", source)
        proxy.lose_reply = True
        pending = task("update", "FIX-1", "--expect-version", "2", "--title", "Recovered", lost=True)
        check(not proxy.lose_reply, "update never committed")
        show = task("show", "FIX-1")
        history = task("history", "FIX-1")
        check(show["data"]["version"] == 3 and show["data"]["title"] == "Recovered", "wrong pre-dump version")
        check(len(history["data"]["items"]) == 3, "missing pre-dump events")
        last_event = str(history["data"]["items"][-1]["event_id"])
        snapshot = task("history", "FIX-1", "--event", last_event)
        check(snapshot["data"]["items"][0]["snapshot"]["body"].encode() == body.read_bytes(),
              "snapshot body changed before the dump")

    # The original service is stopped. Restore into a different, empty database.
    docker("exec", db, "pg_dump", "-U", "tasks", "-Fc", "-f", "/tmp/tasks.dump", "original")
    docker("exec", db, "pg_restore", "-U", "tasks", "--exit-on-error", "--single-transaction",
           "--no-owner", "--no-acl", "-d", "restored", "/tmp/tasks.dump")
    restored = server("restored")
    for action in ("migrate", "info"):
        check(admin(restored, action)["server_id"] == identity, f"identity changed on {action}")
    with serve(restored, proxy):
        check(call("remote", "pending")["data"]["items"][0]["request_id"] == pending, "lost pending ID")
        replay = call("remote", "reconcile", pending)
        check(replay["data"]["version"] == 3, "receipt replay did not return the committed result")
        check(not call("remote", "pending")["data"]["items"], "pending request not cleared")
        check(task("show", "FIX-1") == show and task("history", "FIX-1") == history, "history or task changed")
        check(task("history", "FIX-1", "--event", last_event) == snapshot, "event snapshot changed")
        matches = task("search", "recovered", "--ranked")["data"]["items"]
        check(len(matches) == 1 and matches[0]["id"] == 1, "restored search index missed the task")
        target = root / "restored.bin"
        task("attachment", "get", "FIX-1", "A1", "--out", target)
        check(target.read_bytes() == source.read_bytes(), "attachment bytes changed")
    admin(restored, "revoke", enrolled["credential_id"])
    print("Verified read-only image, signed requests, PostgreSQL dump and restore, identity, replay, history, search and bytes.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--image", required=True)
    args = parser.parse_args()
    for setting in ("TASKS_PROJECT", "TASKS_WINDOWS_EXE", "TASKS_ORIGIN_CONTEXT", "TASKS_PG_CONFIG"):
        os.environ.pop(setting, None)
    with tempfile.TemporaryDirectory(prefix="tasks-restore-") as directory, ExitStack() as cleanup:
        verify(args.cli.resolve(strict=True), args.image, Path(directory), cleanup)
