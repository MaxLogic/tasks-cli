"""Run one native test command against a fresh loopback PostgreSQL 19 database."""

from contextlib import contextmanager
import csv
import hashlib
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
import zipfile


WINDOWS_BINARIES = "https://get.enterprisedb.com/postgresql/postgresql-19.0-1-windows-x64-binaries.zip"
WINDOWS_SHA256 = "bc397f1e58f018e364262074c2e9d960f6169e7436892dbe6e73313d1bb201ff"
HOST = "127.0.0.1"


@contextmanager
def windows_server(root, password):
    """Use a private cluster without installing or modifying a system service."""
    # initdb starts PostgreSQL with a restricted token. Python 3.13+ uses
    # OWNER RIGHTS on Windows temporary directories, which that token cannot
    # use. Give the same account explicit access to this new directory only.
    user = subprocess.check_output(["whoami.exe", "/user", "/fo", "csv", "/nh"])
    sid = next(csv.reader([user.decode("ascii", errors="replace")]))[1]
    subprocess.run(["icacls.exe", root, "/grant", f"*{sid}:(OI)(CI)F"], check=True,
                   stdout=subprocess.DEVNULL)
    archive = root / "pg.zip"
    urllib.request.urlretrieve(WINDOWS_BINARIES, archive)
    with archive.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != WINDOWS_SHA256:
            raise RuntimeError("Unexpected checksum for PostgreSQL Windows binaries")
    with zipfile.ZipFile(archive) as distribution:
        distribution.extractall(root)
    tools = root / "pgsql" / "bin"
    data = root / "cluster"
    pwfile = root / "admin-password"
    pwfile.write_text(password, encoding="ascii")
    subprocess.run([tools / "initdb.exe", "-D", data, "-U", "postgres", "-A", "scram-sha-256",
                    "--pwfile", pwfile, "--encoding=UTF8", "--locale=C"], check=True)
    pwfile.unlink()
    with socket.socket() as reservation:
        reservation.bind((HOST, 0))
        port = reservation.getsockname()[1]
    ctl = [tools / "pg_ctl.exe", "-D", data, "-w"]
    subprocess.run([*ctl, "-l", root / "server.log", "-o", f"-h {HOST} -p {port}", "start"], check=True)
    try:
        yield port, [tools / "psql.exe", "-h", HOST, "-p", str(port)]
    finally:
        subprocess.run([*ctl, "-m", "fast", "stop"], check=True)


@contextmanager
def docker_server(_root, password):
    """Publish only a random loopback port and remove the database on exit."""
    container = subprocess.check_output(
        ["docker", "run", "--rm", "-d", "-p", f"{HOST}::5432", "-e", "POSTGRES_PASSWORD",
         "--tmpfs", "/var/lib/postgresql:rw,size=1g", "postgres:19-alpine"],
        env=dict(os.environ, POSTGRES_PASSWORD=password), text=True,
    ).strip()
    try:
        address = subprocess.check_output(["docker", "port", container, "5432/tcp"], text=True)
        port = int(address.strip().rsplit(":", 1)[1])
        for _ in range(60):
            # The temporary server in the image's init script uses a Unix socket.
            if subprocess.call(["docker", "exec", container, "pg_isready", "-qh", HOST, "-U", "postgres"]) == 0:
                break
            time.sleep(1)
        else:
            raise RuntimeError("PostgreSQL never started listening")
        yield port, ["docker", "exec", "-i", "-e", "PROBE_PASSWORD", container, "psql"]
    finally:
        subprocess.run(["docker", "stop", container], check=True)


def run(command):
    # All descendants, including initdb and psql, must use this cluster.
    # PGHOSTADDR and PGSERVICE can override an explicit loopback hostname.
    for key in list(os.environ):
        if key.startswith("PG") or key in ("TASKS_PG_CONFIG", "TASKS_PROJECT", "TASKS_WINDOWS_EXE"):
            del os.environ[key]
    server = windows_server if os.name == "nt" else docker_server
    admin = secrets.token_hex(24)
    password = secrets.token_hex(24)
    with tempfile.TemporaryDirectory(prefix="tasks-ci-") as directory:
        root = Path(directory)
        with server(root, admin) as (port, psql):
            subprocess.run(
                [*psql, "-Xw", "-U", "postgres", "-d", "postgres", "-v", "ON_ERROR_STOP=1"],
                env=dict(os.environ, PGPASSWORD=admin, PROBE_PASSWORD=password),
                input=r"""\getenv password PROBE_PASSWORD
CREATE ROLE tasks_test LOGIN PASSWORD :'password';
CREATE DATABASE tasks_test OWNER tasks_test;
REVOKE ALL ON DATABASE tasks_test FROM PUBLIC;
""", text=True, check=True,
            )
            config = root / "client.cfg"
            config.write_text(f"host={HOST} port={port} dbname=tasks_test user=tasks_test password={password}\n",
                              encoding="ascii")
            config.chmod(0o600)
            env = dict(os.environ, TASKS_TEST_PG_CONFIG=str(config), TASKS_NO_SENTRY="1")
            return subprocess.call(command, env=env)


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit("usage: python release/with-postgres.py COMMAND [ARG ...]")
    sys.exit(run(sys.argv[1:]))
