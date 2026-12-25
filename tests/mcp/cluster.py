"""Disposable local deployment for MCP tests. No inherited Core configuration."""

from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import socket
import subprocess
import tempfile
import time
from urllib.request import urlopen
import uuid

IMAGE = "ghcr.io/rootcx/postgresql:16-pgmq1.5.0-rootcx1@sha256:0b6588e34adb8ba0b34b87cb9799e0b1c6d56fec6397a8b0fb1a3874dd523c4d"
BINARY = Path(os.environ.get("CARGO_TARGET_DIR", "target")) / "debug/rootcx-core"
CLI = Path(os.environ.get("GOVERUN_CLI", BINARY.with_name("goverun"))).absolute()


def port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def docker(*args):
    return subprocess.check_output(["docker", *args], text=True).strip()


class Core:
    def __init__(self, path, env):
        self.path, self.env = path, env
        self.base = "http://localhost:" + env["ROOTCX_PORT"]
        self.process = None

    def start(self):
        with (self.path / "core.log").open("a") as log:
            self.process = subprocess.Popen([BINARY], env=self.env, stdout=log, stderr=log)
        for _ in range(160):
            if self.process.poll() is not None:
                break
            try:
                with urlopen(self.base + "/ready", timeout=1) as r:
                    if r.status == 200:
                        return
            except OSError:
                time.sleep(0.15)
        tail = (self.path / "core.log").read_text()[-500:]
        raise RuntimeError("Core did not start " + re.sub(r"[\w-]{25,}", "…", tail))

    def stop(self):
        if self.process and self.process.poll() is None:
            self.process.kill()
            self.process.wait(timeout=10)


@contextmanager
def cluster(config):
    bun = os.getenv("BUN_PATH") or shutil.which("bun")
    if not bun or not BINARY.exists():
        raise RuntimeError("Build rootcx-core and install Bun before starting the test")
    password = secrets.token_hex(18)
    db = docker(
        "run",
        "--rm",
        "-d",
        "-p",
        "127.0.0.1::5432",
        "-e",
        "PGDATA=/var/lib/postgresql/pgdata",
        "-e",
        "POSTGRES_DB=goverun",
        "-e",
        "POSTGRES_USER=goverun",
        "-e",
        "POSTGRES_PASSWORD=" + password,
        "--entrypoint",
        "/pg-entrypoint.sh",
        IMAGE,
    )
    try:
        addr = docker("port", db, "5432/tcp")
        assert addr.startswith("127.0.0.1:")
        url = f"postgres://goverun:{password}@{addr}/goverun"

        def sql(statement):
            result = subprocess.run(
                ["psql", "-X", "-qAt", "-v", "ON_ERROR_STOP=1"],
                text=True,
                input=statement,
                env=dict(
                    PGDATABASE="goverun",
                    PGUSER="goverun",
                    PGHOST="127.0.0.1",
                    PGPORT=addr.split(":")[1],
                    PGPASSWORD=password,
                    PATH=os.environ["PATH"],
                ),
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            if result.returncode:
                raise RuntimeError(result.stderr[:350])
            return result.stdout.strip()

        for _ in range(120):
            try:
                if sql("SELECT 1") == "1":
                    break
            except RuntimeError:
                time.sleep(0.2)
        else:
            raise RuntimeError("The disposable PostgreSQL instance did not start")
        with tempfile.TemporaryDirectory() as work:
            bootstrap = secrets.token_urlsafe(32)
            origin = str(port())
            public = "http://localhost:" + origin
            env = dict(
                PATH=os.environ["PATH"],
                DATABASE_URL=url,
                BUN_PATH=bun,
                HOME=work,
                GOVERUN_NATIVE_AUTH="1",
                GOVERUN_PASSKEY_ORIGIN=public,
                GOVERUN_BOOTSTRAP_SHA256=hashlib.sha256(bootstrap.encode()).hexdigest(),
                ROOTCX_PUBLIC_URL=public,
                ROOTCX_POOLED_INGRESS="1",
                GOVERUN_REPLICATED_CORE="1",
                ROOTCX_NATIVE_EXECUTIONS="1",
                ROOTCX_MASTER_KEY=secrets.token_hex(32),
                ROOTCX_JWT_SECRET=secrets.token_hex(32),
                ROOTCX_RESOURCES=work + "/resources",
            )
            Path(env["ROOTCX_RESOURCES"]).mkdir()
            env.update({"GOVERUN_MCP_" + k.upper(): json.dumps(v) for k, v in config.items()})

            def replica(number):
                d = Path(work) / number
                d.mkdir()
                return Core(d, dict(env, ROOTCX_PORT=number, ROOTCX_DATA_DIR=str(d)))

            a = replica(origin)
            try:
                a.start()
                b = replica(str(port()))
                try:
                    yield a, b, bootstrap, sql
                finally:
                    b.stop()
            finally:
                a.stop()
    finally:
        docker("rm", "-f", db)


def fixture(sql, people):
    source = Path("core/src/mcp_business/fixture.sql").read_text()
    source = re.sub(
        r"-- BEGIN synthetic accounts.*?-- END synthetic accounts", "", source, flags=re.S
    )
    for i, p in enumerate(people, 1):
        source = source.replace(
            "10000000-0000-4000-8000-00000000000" + str(i), str(uuid.UUID(p.id))
        )
    sql("BEGIN;\n" + source + "\nCOMMIT;")
