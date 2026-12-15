"""Runs over loopback in the test tenant Core pod. Only synthetic employees use these endpoints."""
import asyncio
import concurrent.futures
import http.client
import json
import math
import random
import sys
import time
from collections import Counter, defaultdict
from urllib.parse import parse_qs, urlsplit
from uuid import UUID, uuid4

admin, tenant, count, foreign, *options = json.load(sys.stdin)
released = bool(options) and options[0] == "release"
baseline = options[1] if released else {}
port = 9100 if released else 9300

def app_path(app):
    return f"/api/v1/native/pooled/{app}/op" if released else "/"+app
APPS = {"expenses":("notes","note_no","body"), "procurement":("requests","reference","status"),
        "support":("tickets","reference","status")}
ROLES = ("edit","own","all","empty")
benchmark = options[2] if released and len(options) > 2 else None
run = benchmark["cohort"] if benchmark else uuid4().hex[:12]
pool_size = benchmark["size"] if benchmark else 1
stage_samples = defaultdict(list)


def distribution(samples):
    ordered = sorted(samples)
    return {f"p{p}_ms":round(ordered[math.ceil(p * len(ordered) / 100) - 1], 2) for p in (50,95,99)}


def profile(n, app):
    # Léa and Paul both have owner-only read access in all three apps.
    return ROLES[(n if n < 4 else n + list(APPS).index(app)) % 4]


def api(path, body=None, token=None):
    con = http.client.HTTPConnection("127.0.0.1",9100,timeout=30)
    try:
        con.request("GET" if body is None else "POST", "/api/v1/" + path,
                    None if body is None else json.dumps(body),
                    {"Content-Type":"application/json","Authorization":"Bearer " + (token or "")})
        resp = con.getresponse()
        if resp.status not in (200,201):
            raise AssertionError(f"Core {path}: HTTP {resp.status}")
        return json.load(resp)
    finally:
        con.close()


def seed(n):
    roles = [f"pooled-{app}-{profile(n,app)}" for app in APPS]
    if released and n % 2 == 0:
        roles.append("direct-reader")
    invitation = api("auth/magic-link/generate", {"email":f"employee-{n}-{run}@poc.invalid","roles":roles}, admin)
    magic = parse_qs(urlsplit(invitation["magicLinkUrl"]).query)["token"][0]
    user = api("auth/magic-link/consume", {"token":magic})
    uid, token = user["user"]["id"], user["accessToken"]
    entries = {}
    for app, (entity, ref, field) in APPS.items():
        name = f"{tenant}/{app}/{run}/{n}"
        if benchmark and benchmark["rows"]:
            owner, key, state = benchmark["rows"][name]
            assert uid == owner
            entries[app] = {"id":key, "ref":name, "state":state}
            continue
        row = api(f"apps/{app}/collections/{entity}",
                  {"owner_id":uid,ref:name,"tenant":tenant,field:"Initial"},admin)
        entries[app] = {"id":row["id"], "ref":name, "state":"Initial"}
    return uid, token, entries


with concurrent.futures.ThreadPoolExecutor(max_workers=8) as workers:
    users = list(workers.map(seed, range(count)))
assert len({u[0] for u in users}) == count
evidence = {}
committed = []
seen = set()
latencies = []
direct_latencies = []
direct_seconds = []
direct_calls = []
wave_seconds = []
peak = 0


async def wave(app_name, jobs):
    # Connect every client before releasing a single request; count overlapping intervals.
    sockets = await asyncio.wait_for(asyncio.gather(*(asyncio.open_connection("127.0.0.1",port) for _ in jobs)), 30)
    async def one(job, sock):
        n, op, target = job[:3]
        app = app_name if len(job) == 3 else job[3]
        user, token, rows = users[n]
        value = f"{run}-{uuid4().hex[:10]}"
        data = {"op":op, "target":users[target][2][app]["id"], "value":value}
        body = json.dumps(data).encode()
        reader, writer = sock
        start = time.monotonic_ns()
        try:
            path = f"/api/v1/native/pooled/{app}/services" if op == "direct" else app_path(app)
            writer.write(f"POST {path} HTTP/1.0\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {len(body)}\r\n\r\n".encode() + body)
            await writer.drain()
            hdr, body = (await asyncio.wait_for(reader.read(),60)).split(b"\r\n\r\n",1)
            end = time.monotonic_ns()
            code = int(hdr.split()[1])
            expected_status = 409 if op == "fault" else 200
            assert code == expected_status, (app,n,op,code,body[:150])
            trace = str(UUID(next(h.split(b":",1)[1].strip().decode() for h in hdr.splitlines() if h.lower().startswith(b"x-rootcx-trace:"))))
            result = json.loads(body)
            role = profile(n,app)
            if op == "direct":
                expected = 200 if n % 2 == 0 else 403
                assert result["direct"] == expected, (app, n, result.get("direct"), expected)
                if expected == 200:
                    assert result["application"] == app
                direct_calls.append([trace, app, user, expected])
                if benchmark:
                    segment = app if app_name else "mixed"
                    acquired, orm, service = (float(result[key]) for key in ("acquireMs","ormMs","serviceMs"))
                    assert 0 <= acquired <= orm and service >= 0
                    stage_samples[segment].append(((end-start)/1e6, acquired, orm, service))
            if op in ("list","unbound","direct"):
                visible = [] if role == "empty" or op == "unbound" else (
                    baseline.get(app,[]) + [u[2][app]["ref"] for u in users] if role == "all" else [rows[app]["ref"]])
                assert sorted(result["rows"]) == sorted(visible), (app,n,op,role,len(result["rows"]),len(visible))
            elif op != "fault":
                expected = int(n == target and role == "edit" and op != "unbound-write")
                assert result["changed"] == expected, (app,n,op,role,result["changed"],expected)
                if expected and op == "write":
                    rows[app]["state"] = value
                    committed.append([app, user, rows[app]["id"], trace, value])
            pid, xid = result["pid"], result["xid"]
            assert (pid,xid) not in seen, (app,pid,xid)
            seen.add((pid,xid))
            entry = evidence.setdefault(app, {"pids":set(),"employees":set(),"counts":Counter(),"ids":[]})
            entry["pids"].add(pid)
            entry["employees"].add(user)
            label = "foreign-write" if op == "write" and n != target else op
            entry["counts"][label] += 1
            entry["ids"].append((int(xid),n,pid,op))
            return start,end
        finally:
            writer.close()
    samples = await asyncio.gather(*(one(j,s) for j,s in zip(jobs,sockets)))
    live = highest = 0
    for _,delta in sorted([(a,1) for a,b in samples]+[(b,-1) for a,b in samples]):
        live += delta
        highest = max(live,highest)
    assert highest == len(jobs)
    global peak
    peak = max(peak, highest)
    if len(jobs) == count:
        direct = jobs[0][1] == "direct"
        durations = direct_seconds if direct else wave_seconds
        timings = direct_latencies if direct else latencies
        durations.append((max(b for a,b in samples)-min(a for a,b in samples))/1e9)
        timings.extend((b-a)/1e6 for a,b in samples)


def relay(app, token, op="list"):
    conn = http.client.HTTPConnection("127.0.0.1",port,timeout=15)
    try:
        conn.request("POST",app_path(app),json.dumps({"op":op}),{"Authorization":"Bearer "+token})
        r = conn.getresponse()
        return r.status, json.loads(r.read() or "{}")
    finally:
        conn.close()


async def exercise():
    for index,app in enumerate(APPS):
        # Sequential handoffs after each terminal path, with different identities.
        for n, op in [(0,"list"),(1,"list"),(0,"rollback"),(1,"unbound"),(1,"list"),
                      (0,"fault"),(1,"unbound"),(1,"list"),(0,"list")]:
            await wave(app, [(n,op,n)])
        for k, op in enumerate(("list","write","foreign","rollback","unbound","unbound-write","list")):
            order = list(range(count))
            random.Random(2000 + 10*index + k).shuffle(order)
            await wave(app, [(n, "write" if op=="foreign" else op, (n+1)%count if op=="foreign" else n) for n in order])
        role = {"userId":users[0][0],"role":f"pooled-{app}-edit"}
        api("roles/revoke",role,admin)
        status, denied = relay(app, users[0][1])
        if released:
            assert status == 403, (app,status)
        else:
            assert status == 200 and denied["rows"] == [] and denied["pid"] in evidence[app]["pids"]
        # Reuse the same bearer and connection after withdrawal. Its own row must be unwritable.
        conn = http.client.HTTPConnection("127.0.0.1",port,timeout=15)
        try:
            conn.request("POST",app_path(app),json.dumps({"op":"write","target":users[0][2][app]["id"],"value":"withdrawn"}),
                         {"Authorization":"Bearer "+users[0][1]})
            response = conn.getresponse()
            denied_write = json.load(response)
            if released:
                assert response.status == 403
            else:
                assert response.status == 200 and denied_write["changed"] == 0 and denied_write["pid"] == denied["pid"]
        finally:
            conn.close()
        assert relay(app, users[1][1])[1]["rows"] == [users[1][2][app]["ref"]]
        api("roles/assign",role,admin)
        await wave(app,[(0,"list",0)])
        assert relay(app, foreign)[0] == 401
    for turn in range(3):
        await wave(None, [(n, "list", n, list(APPS)[(n+turn)%3]) for n in range(count)])
    for turn in range(3):
        await wave(None, [(n, "write", n, list(APPS)[(n+turn)%3]) for n in range(count)])
    if released:
        for app in APPS:
            await wave(app, [(n, "direct", n) for n in range(count)])
        for turn in range(3):
            await wave(None, [(n, "direct", n, list(APPS)[(n+turn)%3]) for n in range(count)])
    assert peak == count


asyncio.run(exercise())
summary = {}
for app, e in evidence.items():
    assert len(e["pids"]) == pool_size and len(e["employees"]) == count, (app, pool_size, len(e["pids"]))
    connections = []
    for pid in sorted(e["pids"]):
        history = [(n,op) for xid,n,backend,op in sorted(e["ids"]) if backend==pid]
        ids = [n for n,op in history]
        changes = sum(a!=b for a,b in zip(ids,ids[1:]))
        assert changes and len(set(ids)) >= 2, (app, pid, "connection never reused across employees")
        connections.append({"pid":pid,"transactions":len(ids),"employees":len(set(ids)),
                            "identity_changes":changes,"unbound_checks":sum(op.startswith("unbound") for n,op in history)})
    summary[app] = {"connections":connections,"identity_changes":sum(c["identity_changes"] for c in connections),
                    "operations":dict(e["counts"]),"profiles":dict(Counter(profile(i,app) for i in range(count)))}
    if pool_size == 1:
        summary[app].update(backend_pid=connections[0]["pid"],employees_on_connection=count)
latencies.sort()
extra = {}
if released:
    direct_latencies.sort()
    size = len(direct_latencies)
    assert size == len(direct_calls) == count * 6
    extra = {"direct_calls":direct_calls, "direct":{"waves":6, "requests":size, "allowed":size//2, "denied":size//2,
             "requests_per_second":round(size/sum(direct_seconds),2),
             "p95_ms":round(direct_latencies[math.ceil(0.95*size)-1],1),
             "p99_ms":round(direct_latencies[math.ceil(0.99*size)-1],1)}}
if benchmark:
    assert {k:len(v) for k,v in stage_samples.items()} == {**dict.fromkeys(APPS,count),"mixed":3*count}
    stages = ("client","acquire_or_begin","orm_including_acquire","direct_https")
    extra["direct"]["segments"] = {
        group:{"requests":len(v), **{key:distribution(samples) for key,samples in zip(stages,zip(*v))}}
        for group,v in stage_samples.items()
    }
    extra["direct"].update(distribution(direct_latencies))
    extra["ordinary"] = distribution(latencies)
print(json.dumps({**extra,"identities":count,"peak_in_flight":peak,"mixed_app_waves":9 if released else 6,"apps":summary,
                  "measured_wave_requests":len(latencies),"wave_requests_per_second":round(len(latencies)/sum(wave_seconds),2),
                  "unexpected_http_results":0,"transactions_checked":len(seen),"latency_p95_ms":round(latencies[math.ceil(.95*len(latencies))-1],1),
                  "committed":committed,"final":[[a,u[0],r["id"],r["ref"],r["state"]]
                                                 for u in users for a,r in u[2].items()]}))
