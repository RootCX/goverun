"""Private multi-node kind only. Keep both synthetic tenants reading through the TLS edge."""

import http.client
import json
import re
import socket
import ssl
import subprocess
import sys
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from profile import Profile
from threading import Event
from urllib.parse import urlsplit
from uuid import uuid4

from qualify import sample
from verify import TENANTS


class Session:
    def __init__(self, p, port):
        self.p = p
        self.port = port
        self.host = "tasks." + p.ns[-1] + ".apps.test"
        self.tls = ssl.create_default_context(cafile=str(p.private / "ca.crt"))
        self.email = "live-" + uuid4().hex[:8]
        self.admin = p.t.operator_token()
        person = p.t.invite(self.email, self.admin)
        self.user = person["user"]["id"]
        self.assignment = {"userId": self.user, "role": "web-edit"}
        p.t.api("/api/v1/roles/assign", self.assignment, self.admin)
        launch = p.t.api("/api/v1/apps/tasks/web-session", {}, person["accessToken"])
        code = urlsplit(launch["url"]).fragment
        assert self.request("POST", "/.goverun/login", code) == 204
        p.t.api(
            "/api/v1/apps/tasks/collections/tasks",
            {"title": self.email + "-owned", "owner_id": self.user, "done": False},
            self.admin,
        )
        assert self.request() == 200

    def request(self, method="GET", path="/", body=None):
        conn = http.client.HTTPSConnection(self.host, timeout=2, context=self.tls)
        conn._create_connection = lambda addr, *args, **kw: socket.create_connection(
            ("127.0.0.1", self.port), timeout=2
        )
        try:
            headers = {"Origin": "https://" + self.host, "Accept": "text/html"}
            if hasattr(self, "cookie"):
                headers["Cookie"] = self.cookie
            conn.request(method, path, body=body, headers=headers)
            r = conn.getresponse()
            text = r.read().decode()
            if method == "POST":
                self.cookie = r.getheader("set-cookie").split(";")[0]
            if r.status == 200:
                if self.email + "@poc.invalid" not in text and not re.search(
                    r"live-[a-f0-9]{8}-owned", text
                ):
                    return -1
                assert self.email + "@poc.invalid" in text and self.email + "-owned" in text
                assert len(set(re.findall(r"live-[a-f0-9]{8}-owned", text))) == 1
            return r.status
        finally:
            conn.close()

    def revoke(self):
        self.p.t.api("/api/v1/roles/revoke", self.assignment, self.admin)
        assert self.request() in (401, 403)


def leader(p):
    rows = json.loads(p.run("get", "pod", "-l", "component=core", "-o", "json"))["items"]
    names = {
        r["status"]["podIP"]: r["metadata"]["name"]
        for r in rows
        if not r["metadata"].get("deletionTimestamp")
    }
    assert len(names) == 2
    # A working leader can mask a second Core still issuing unusable grants
    # after promotion. Both dedicated sessions must be on the new primary.
    sessions = json.loads(p.t.sql("""SELECT json_agg(json_build_array(host(s.client_addr),
        EXISTS (SELECT FROM pg_locks l WHERE l.pid=s.pid AND l.locktype='advisory' AND l.granted)))
        FROM pg_stat_activity s WHERE s.datname=current_database() AND s.usename=current_user
        AND s.application_name LIKE 'goverun-%' AND s.backend_type='client backend'"""))
    assert sorted(ip for ip, _ in sessions) == sorted(names), sessions
    (address,) = [ip for ip, elected in sessions if elected]
    return names[address]


def primary(p):
    return p.run("get", "clusters.postgresql.cnpg.io", "pg", "-o", "jsonpath={.status.currentPrimary}")


def run(state, port, kind):
    a, b = [Profile(state, ns) for ns in TENANTS]
    person, control = Session(a, port), Session(b, port)
    before = sample(a)
    old = primary(a)
    core = leader(a)
    assert (
        a.t.sql(
            "SELECT count(*) FROM pg_stat_replication WHERE state='streaming' AND sync_state IN ('quorum','sync')"
        )
        == "2"
    )
    assert re.fullmatch("pg-[0-9]+", old) and re.fullmatch("core-[a-z0-9]+-[a-z0-9]+", core)
    victim = core if kind == "core" else old
    if kind == "application":
        tasks = json.loads(a.run("get", "pod", "-l", "execution=tasks-pool", "-o", "json"))["items"]
        assert len(tasks) == 2
        victim = tasks[0]["metadata"]["name"]
        assert re.fullmatch("rx-tasks-[a-z0-9]+-[a-z0-9]+", victim)
    stop = Event()

    def writer():
        acknowledged = []
        failed = []
        while not stop.is_set() and len(acknowledged) + len(failed) < 240:
            title = "write-" + uuid4().hex
            try:
                status, row = a.t.api_response(
                    "/api/v1/apps/tasks/collections/tasks",
                    {"title": title, "owner_id": person.user, "done": False},
                    person.admin,
                )
                if status in (200, 201):
                    acknowledged.append([row["id"], title])
                else:
                    failed.append(title)
            except (subprocess.CalledProcessError, subprocess.TimeoutExpired, ValueError):
                failed.append(title)
            stop.wait(0.35)
        return acknowledged, failed

    worker = ThreadPoolExecutor(max_workers=1)
    pending = worker.submit(writer)
    time.sleep(1)
    t0 = time.monotonic()
    a.run("delete", "pod", victim, "--wait=false")
    measurements = []
    deadline = t0 + 160
    nextcheck = t0 + 1
    recovered = False
    while time.monotonic() < deadline:
        row = []
        for client in (person, control):
            try:
                row.append(client.request())
            except (OSError, http.client.HTTPException):
                row.append(0)
        measurements.append([round(time.monotonic() - t0, 3), *row])
        if time.monotonic() >= nextcheck:
            nextcheck = time.monotonic() + 2
            if kind in ("core", "application"):
                pods = json.loads(
                    a.run(
                        "get",
                        "pod",
                        "-l",
                        "component=core" if kind == "core" else "execution=tasks-pool",
                        "-o",
                        "json",
                    )
                )["items"]
                recovered = (
                    sum(
                        all(c["ready"] for c in r["status"].get("containerStatuses", []))
                        and r["status"].get("phase") == "Running"
                        and r["metadata"]["name"] != victim
                        for r in pods
                    )
                    == 2
                )
            else:
                recovered = primary(a) not in ("", old)
        if recovered and len(measurements) >= 10 and all(r[1] == 200 for r in measurements[-8:]):
            break
        time.sleep(0.2)
    stop.set()
    writes, failed = pending.result()
    worker.shutdown()
    result = {
        "writes_acknowledged": len(writes),
        "writes_unconfirmed": len(failed),
        "victim": victim,
        "samples": measurements,
        "affected": dict(Counter(r[1] for r in measurements)),
        "control": dict(Counter(r[2] for r in measurements)),
        "replacement_seen": recovered,
    }
    assert recovered and all(r[1:] == [200, 200] for r in measurements[-8:])
    assert all(r[2] == 200 for r in measurements)
    if kind == "postgres":
        a.run("wait", "--for=condition=Ready", "cluster.postgresql.cnpg.io/pg", "--timeout=180s")
    a.run("rollout", "status", "deploy/core", "--timeout=120s")
    assert before == sample(a)
    assert writes
    for record, title in writes:
        from uuid import UUID

        record = str(UUID(record))
        assert (
            a.t.sql(f"""SELECT count(*) FROM tasks.tasks t JOIN rootcx_system.audit_log a ON a.record_id=t.id::text
          WHERE t.id='{record}' AND t.title='{title}' AND t.owner_id='{person.user}' AND a.operation='INSERT'""")
            == "1"
        )
    result["writes_and_traces_verified"] = len(writes)
    committed = 0
    for title in failed:
        matches = a.t.sql(f"""SELECT count(*),count(a.record_id) FROM tasks.tasks t LEFT JOIN rootcx_system.audit_log a
          ON a.record_id=t.id::text AND a.operation='INSERT' WHERE t.title='{title}' AND t.owner_id='{person.user}'""")
        assert matches in ("0|0", "1|1")
        committed += int(matches[0])
    result["unconfirmed_committed_and_audited"] = committed
    result["unconfirmed_absent"] = len(failed) - committed
    assert all(r[1] != -1 for r in measurements)
    assert leader(a) != core or kind != "core"
    assert person.request() == control.request() == 200
    person.revoke()
    control.revoke()
    result.update(
        primary_before=old,
        primary_after=primary(a),
        leader_before=core,
        leader_after=leader(a),
        reconciled=before,
        revoke_after=True,
    )
    (state / (kind + "-failover.json")).write_text(json.dumps(result, indent=2))
    print(kind, result["affected"], result["control"], flush=True)


if __name__ == "__main__":
    state = Path(sys.argv[1])
    if not re.fullmatch("rootcx-poc-[a-f0-9]{12}", (state / "name").read_text().strip()):
        raise RuntimeError("private qualification cluster required")
    edge = Profile(state, "edge")
    with subprocess.Popen(
        edge.k + ["port-forward", "--address=127.0.0.1", "deploy/traefik", ":8443"],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    ) as tunnel:
        try:
            port = int(re.search(r"127[.]0[.]0[.]1:(\d+)", tunnel.stdout.readline())[1])
            for kind in sys.argv[2:]:
                assert kind in ("core", "postgres", "application")
                run(state, port, kind)
        finally:
            tunnel.terminate()
