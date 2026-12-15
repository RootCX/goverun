"""Private TLS/SSR soak with two tenants. No employee credentials enter result files."""

import http.client
import json
import math
import re
import socket
import ssl
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from profile import Profile
from urllib.parse import urlsplit
from uuid import uuid4

from verify import TENANTS

# Synchronous user provisioning uses the normal invitation and launch APIs inside Core.
PROVISION = """
import concurrent.futures,json,sys,urllib.request
from urllib.parse import parse_qs,urlsplit
token,scope,run,n,initial=json.load(sys.stdin)
def api(path,body,t):
    req=urllib.request.Request('http://127.0.0.1:9100/api/v1/'+path,json.dumps(body).encode(),
        {'Authorization':'Bearer '+t,'Content-Type':'application/json'})
    with urllib.request.urlopen(req,timeout=18) as r: return json.load(r)
def make(i):
    name=f'employee-{scope}-{run}-{i}'
    invite=api('auth/magic-link/generate',{'email':name+'@poc.invalid','roles':['web-edit']},token)
    magic=parse_qs(urlsplit(invite['magicLinkUrl']).query)['token'][0]
    person=api('auth/magic-link/consume',{'token':magic},token)
    if initial: api('apps/tasks/collections/tasks',{'title':'row-'+name,'owner_id':person['user']['id'],'done':False},token)
    return name,api('apps/tasks/web-session',{},person['accessToken'])['url']
with concurrent.futures.ThreadPoolExecutor(max_workers=8) as w:
    print(json.dumps(list(w.map(make,range(n)))))
"""


def stats(values):
    ordered = sorted(values)
    return {f"p{x}_ms": round(ordered[math.ceil(x * len(ordered) / 100) - 1], 1) for x in (50, 95, 99)}


def exercise(state, ns, port, seconds, run, barrier):
    p = Profile(state, ns)
    host = "tasks." + ns[-1] + ".apps.test"
    context = ssl.create_default_context(cafile=str(p.private / "ca.crt"))

    def client():
        conn = http.client.HTTPSConnection(host, timeout=12, context=context)
        conn._create_connection = lambda addr, *args, **kw: socket.create_connection(
            ("127.0.0.1", port), timeout=12
        )
        return conn

    n = 200

    def login(actor):
        name, url = actor
        parsed = urlsplit(url)
        assert parsed.hostname == host
        conn = client()
        try:
            conn.request("POST", parsed.path, parsed.fragment, headers={"Origin": "https://" + host})
            r = conn.getresponse()
            r.read()
            assert r.status == 204, r.status
            return name, r.getheader("set-cookie").split(";")[0]
        finally:
            conn.close()

    def authenticate(initial):
        own = json.loads(
            p.run(
                "exec",
                "-i",
                "deploy/core",
                "-c",
                "sql-gateway",
                "--",
                "python3",
                "-B",
                "-c",
                PROVISION,
                body=json.dumps([p.t.operator_token(), ns[-1], run, n, initial]),
            )
        )

        with ThreadPoolExecutor(max_workers=10) as pool:
            users = list(pool.map(login, own))
        assert len({c for _, c in users}) == n
        return users

    users = authenticate(True)
    print(ns, "sessions ready", flush=True)
    barrier.wait(timeout=90)
    start = time.monotonic()

    def lane(idx):
        conn = client()
        interval = 0.5
        samples = []
        covered = set()
        try:
            while time.monotonic() - start < seconds:
                began = time.monotonic()
                name, cookie = users[(idx + 10 * len(samples)) % n]
                conn.request("GET", "/", headers={"Cookie": cookie, "Accept": "text/html"})
                r = conn.getresponse()
                html = r.read().decode()
                assert r.status == 200, (ns, r.status)
                assert name + "@poc.invalid" in html
                assert set(re.findall(r"row-employee-[ab]-[0-9a-f]{8}-[0-9]+", html)) == {"row-" + name}
                assert "no-store" in r.getheader("cache-control", "")
                covered.add(name)
                dt = time.monotonic() - began
                samples.append(1000 * dt)
                time.sleep(max(0, interval - dt))
        finally:
            conn.close()
        return samples, covered

    with ThreadPoolExecutor(max_workers=10) as pool:
        futures = [pool.submit(lane, i) for i in range(10)]
        # Keep the workload running through normal login renewal, without
        # extending the 15-minute credential lifetime or duplicating tasks.
        if seconds > 600:
            time.sleep(seconds / 2)
            renewed = authenticate(False)
            assert [name for name, _ in renewed] == [name for name, _ in users]
            assert not ({c for _, c in renewed} & {c for _, c in users})
            users = renewed
        rows = [future.result() for future in futures]
    elapsed = time.monotonic() - start
    timings = [t for row, _ in rows for t in row]
    assert len(set.union(*(s for _, s in rows))) == n
    expected = len(timings)
    query = f"""SELECT count(*), count(distinct actor), count(distinct issuer),count(*) FILTER(WHERE status=200)
        FROM pooled.http_audit a JOIN rootcx_system.users u ON a.actor=u.id
        WHERE u.email LIKE 'employee-{ns[-1]}-{run}-%@poc.invalid' AND a.route='web' AND a.verb='GET'"""
    for _ in range(20):
        counts = list(map(int, p.t.sql(query).split("|")))
        if counts[-1] == expected:
            break
        time.sleep(0.5)
    assert counts == [expected, n, 2, expected], (counts, expected)
    return {
        "tenant": ns,
        "identities": n,
        "reauthenticated": n if seconds > 600 else 0,
        "duration": round(elapsed, 2),
        "https_ssr": expected,
        "issuer_sessions": counts[2],
        "audit_reconciled": counts[-1],
        "unexpected": 0,
        **stats(timings),
    }


def main():
    from threading import Barrier

    state = Path(sys.argv[1])
    seconds = int(sys.argv[2])
    edge = Profile(state, "edge")
    run = uuid4().hex[:8]
    barrier = Barrier(2)
    with subprocess.Popen(
        edge.k + ["port-forward", "--address=127.0.0.1", "deploy/traefik", ":8443"],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    ) as tunnel:
        try:
            port = int(re.search(r"127[.]0[.]0[.]1:(\d+)", tunnel.stdout.readline())[1])
            import threading

            def drain():
                for _ in tunnel.stdout:
                    pass

            threading.Thread(target=drain, daemon=True).start()
            with ThreadPoolExecutor(max_workers=2) as pool:
                report = list(
                    pool.map(lambda ns: exercise(state, ns, port, seconds, run, barrier), TENANTS)
                )
            print(report, flush=True)
            (state / f"soak-{seconds}.json").write_text(json.dumps(report, indent=2))
        finally:
            tunnel.terminate()


if __name__ == "__main__":
    main()
