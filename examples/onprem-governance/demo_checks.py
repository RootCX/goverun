"""Verify the three business APIs against the canonical Core rows and audit."""
import json
import subprocess
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

APPS = json.loads((Path(__file__).parent / "chart/files/apps.json").read_text())
ACTORS = ("lea", "paul")

# Run the HTTP client in the connector's network namespace. The request enters
# the application on loopback just like an operator's local port-forward.
_REQUEST = """
import sys, urllib.request
from urllib.error import HTTPError
path, method = sys.argv[1:]
request = urllib.request.Request("http://127.0.0.1:8080" + path, method=method)
try:
    response = urllib.request.urlopen(request, timeout=20)
except HTTPError as exc:
    if exc.code == 503: sys.exit(75)
    raise
with response:
    sys.stdout.buffer.write(response.read())
"""


def app_request(kubectl, demo, actor, method, path):
    return json.loads(subprocess.check_output(kubectl + ["exec", "deploy/" + demo["deployment"] + "-" + actor,
        "-c", "connector", "--", "python3", "-c", _REQUEST, path, method], text=True, timeout=30))


def native_audit(tenant):
    rows = tenant.sql("""
        SELECT a.table_schema,
               CASE WHEN i.id IS NOT NULL AND u.id = e.principal THEN split_part(u.email, '@', 1)
                    ELSE '<unbound>' END,
               a.record_id
        FROM rootcx_system.audit_log a
        LEFT JOIN rootcx_system.native_executions e ON e.login::text = a.trigger_ref
        LEFT JOIN rootcx_system.app_installations i ON i.id = e.installation AND i.app_id = a.table_schema
        LEFT JOIN rootcx_system.users u ON u.id = a.actor_uid
        WHERE a.operation = 'UPDATE';
    """)
    return Counter(rows.splitlines())


def verify_apps(tenant, namespace):
    operator = tenant.operator_token()
    tokens = {actor: tenant.invite(actor, operator)["accessToken"] for actor in ACTORS}
    wanted = Counter()
    for demo in APPS:
        path = f"/api/v1/apps/{demo['id']}/collections/{demo['collection']}"
        rows = tenant.api(path, token=operator)
        if len(rows) != len(ACTORS):
            raise RuntimeError(f"{namespace}/{demo['id']}: unexpected fixture row count")
        for number, actor in enumerate(ACTORS, 1):
            ref = demo["prefix"] + str(number)
            row, = [r for r in rows if r[demo["reference"]] == ref]
            if row[demo["field"]] != demo["initial"]:
                tenant.api(path + "/" + row["id"], {demo["field"]: demo["initial"]}, operator, method="PATCH")
            wanted[f"{demo['id']}|{actor}|{row['id']}"] += 1
    before = native_audit(tenant)

    def exercise(case):
        demo, number, actor = case
        def request(method, path):
            return tenant.api("/api/v1/native/apps/" + demo["id"] + path, token=tokens[actor], method=method)
        record = {"reference": demo["prefix"] + str(number), "tenant": namespace, "status": demo["initial"]}
        if request("GET", demo["list"]) != [record]:
            raise RuntimeError(f"{demo['id']}/{actor}: incorrect tenant, row or initial state")
        changed = request("POST", demo["action"])
        if changed != {"changed": 1}:
            raise RuntimeError(f"{demo['id']}/{actor}: unexpected mutation count {changed}")
        record["status"] = demo["final"]
        if request("GET", demo["list"]) != [record]:
            raise RuntimeError(f"{demo['id']}/{actor}: incorrect row after mutation")
        return f"PASS {namespace}/{demo['id']}/{actor}: {record['reference']} -> {record['status']}"

    cases = [(demo, n, actor) for demo in APPS for n, actor in enumerate(ACTORS, 1)]
    with ThreadPoolExecutor(max_workers=len(cases)) as pool:
        for message in pool.map(exercise, cases):
            print(message, flush=True)
    for demo in APPS:
        path = f"/api/v1/apps/{demo['id']}/collections/{demo['collection']}"
        rows = tenant.api(path, token=operator)
        expected = {(demo["prefix"] + str(n), demo["final"]) for n in (1, 2)}
        if {(r[demo["reference"]], r[demo["field"]]) for r in rows} != expected:
            raise RuntimeError(f"{demo['id']}: native writes differ from canonical Core data")
    if native_audit(tenant) != before + wanted:
        raise RuntimeError(f"{namespace}: canonical audit does not match each actor, app, execution and row")
    print(f"PASS {namespace}: six canonical updates attributed to their execution, app, actor and row", flush=True)
