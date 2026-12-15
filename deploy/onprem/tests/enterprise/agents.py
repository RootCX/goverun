"""Run approved analysis and denied agent requests concurrently with web traffic."""

import json
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from profile import Profile
from uuid import uuid4

from verify import TENANTS

DRIVER = """
import sys,json,time,concurrent.futures,urllib.request
users,seconds=json.load(sys.stdin)
def invoke(i):
    token,note=users[i]
    req=urllib.request.Request('http://127.0.0.1:9100/api/v1/native/pooled/expenses/services',
        json.dumps({"op":"agent","message":"analyze "+note,"repeat":True}).encode(),
        {"Content-Type":"application/json","Authorization":"Bearer "+token})
    with urllib.request.urlopen(req,timeout=10) as r:
        result=json.load(r)
        assert result["direct"]==(200 if i%2==0 else 403),result.get("direct")
        if i%2==0:
            assert result["service"]["response"]=="analysis-complete"
        assert result["retry"]["direct"]==403
        return r.getheader("x-rootcx-trace")
start=time.monotonic()
traces=[]
with concurrent.futures.ThreadPoolExecutor(max_workers=4) as threads:
    while time.monotonic()-start<seconds:
        traces.extend(threads.map(invoke,range(4)))
        time.sleep(2)
print(json.dumps(traces))
"""
state = Path(sys.argv[1])
seconds = int(sys.argv[2])


def check(ns):
    p = Profile(state, ns)
    admin = p.t.operator_token()
    run = uuid4().hex[:8]
    role = "review-" + run
    p.t.api("/api/v1/roles", {"name": role, "permissions": ["app:assistant:invoke"]}, admin)
    users = []
    for i in range(4):
        who = p.t.invite("analyst-" + run + "-" + str(i), admin)
        uid = who["user"]["id"]
        for grant in ["pooled-expenses-edit"] + ([role] if i % 2 == 0 else []):
            p.t.api("/api/v1/roles/assign", {"userId": uid, "role": grant}, admin)
        note = p.t.api(
            "/api/v1/apps/expenses/collections/notes",
            {"owner_id": uid, "tenant": ns, "note_no": run + str(i), "body": "intact"},
            admin,
        )
        users.append([who["accessToken"], note["id"]])
    start = time.monotonic()
    traces = json.loads(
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
            DRIVER,
            body=json.dumps([users, seconds]),
        )
    )
    from uuid import UUID

    parent = ",".join("'" + str(UUID(s)) + "'" for s in traces)
    values = p.t.sql(f"""SELECT count(*),count(*) FILTER(WHERE c.status=200),count(*) FILTER(WHERE c.status=403)
        FROM pooled.http_audit c JOIN pooled.http_audit a ON a.trace=c.parent_trace
        WHERE a.trace IN ({parent}) AND c.actor=a.actor AND a.status=200 AND c.target='assistant'""")
    matched, yes, no = map(int, values.split("|"))
    assert matched == 2 * len(traces) and yes == len(traces) // 2 and yes + no == matched, values
    return {
        "tenant": ns,
        "duration_target_seconds": seconds,
        "duration_including_reconciliation": round(time.monotonic() - start, 2),
        "employees": 4,
        "accepted": yes,
        "denied": no,
        "audit_matched": matched,
    }


with ThreadPoolExecutor(max_workers=2) as workers:
    results = list(workers.map(check, TENANTS))
(state / "agent-soak.json").write_text(json.dumps(results, indent=2))
