"""Acceptance checks run only against the synthetic tenants of the local kind runner."""
import argparse
import ipaddress
import json
import subprocess
from concurrent.futures import ThreadPoolExecutor
from urllib.parse import urlparse

from demo_checks import APPS, app_request, native_audit, verify_apps
from revocation import verify_revocation
from launch_checks import verify_launch
from statement_audit import verify_statement_audit
from sharing_checks import verify_sharing
from agent_checks import verify_agent
from tenant import Tenant

TENANTS = ("rootcx-poc-a", "rootcx-poc-b")


def local_target(config, context):
    if not context.startswith("kind-rootcx-poc-"):
        raise ValueError("Expected the disposable kind POC context")
    base = ["kubectl", "--kubeconfig", config, "--context", context]
    server = subprocess.check_output(base + ["config", "view", "--minify", "-o",
                                               "jsonpath={.clusters[0].cluster.server}"], text=True)
    if not ipaddress.ip_address(urlparse(server).hostname).is_loopback:
        raise ValueError("Expected a loopback Kubernetes API")

    return base


def verify(config, context):
    base = local_target(config, context)

    def kube(tenant, *args):
        return subprocess.check_output(base + ["-n", tenant, *args], text=True, timeout=40).strip()

    tenants = {ns: Tenant(base + ["-n", ns]) for ns in TENANTS}
    with ThreadPoolExecutor(max_workers=2) as pool:
        list(pool.map(lambda ns: verify_apps(tenants[ns], ns), TENANTS))

    def addresses(tenant, service, selector):
        svc = kube(tenant, "get", "service", service, "-o", "jsonpath={.spec.clusterIP}")
        pods = json.loads(kube(tenant, "get", "pods", "-l", selector, "-o", "json"))
        if len(pods["items"]) != 1:
            raise RuntimeError(f"Expected one {service} pod in {tenant}")
        return [svc, pods["items"][0]["status"]["podIP"]]

    endpoints = {t: {c: addresses(t, c, "component=" + c) for c in ("core", "postgres")} for t in TENANTS}
    peers = {t: {app["id"]: addresses(t, app["deployment"] + "-paul", "execution=" + app["id"] + "-paul")
                 for app in APPS} for t in TENANTS}
    for tenant, other in (TENANTS, TENANTS[::-1]):
        peer_identity = tenants[other].invite("lea", tenants[other].operator_token())
        if tenants[tenant].api_response("/api/v1/native/apps/expenses/notes", token=peer_identity["accessToken"])[0] != 401:
            raise RuntimeError("Ingress accepted the other tenant's token")
        if tenants[tenant].api("/health?full=1")["database"]["reachable"] is not True:
            raise RuntimeError(f"{tenant}: Core cannot reach PostgreSQL")
        db = endpoints[tenant]["postgres"]
        peer = endpoints[other]
        # Check both service and pod IPs, using known live endpoints, without DNS.
        forbidden = [(ip, 5432) for ip in db + peer["postgres"]]
        forbidden += [(ip, 9100) for ip in endpoints[tenant]["core"]]
        forbidden += [(ip, port) for ip in peer["core"] for port in (6432, 9100, 7443)]
        forbidden += [(ip, 8443) for ip in peers[other]["expenses"]]
        for index, demo in enumerate(APPS):
            targets = forbidden + [(ip, 8443) for app in (demo, APPS[(index+1) % len(APPS)])
                                   for ip in peers[tenant][app["id"]]]
            deployment = "deploy/" + demo["deployment"] + "-lea"
            # Every container in this pod has the same network policy. No client
            # certificate is supplied to the negative gateway connection.
            result = kube(tenant, "exec", deployment, "-c", "connector", "--",
                          "python3", "-c", NETWORK_CHECK, json.dumps(endpoints[tenant]["core"]),
                          json.dumps(targets), demo["database"], json.dumps([d["database"] for d in APPS]))
            print(f"PASS {tenant}/{demo['id']}: {result}", flush=True)

        verify_statement_audit(tenants[tenant], tenant)
        verify_launch(tenants[tenant], tenant)
        before = native_audit(tenants[tenant])
        verify_revocation(tenants[tenant])
        for demo in APPS:
            visible = app_request(tenants[tenant].kubectl, demo, "lea", "GET", demo["list"])
            if visible != [{"reference": demo["prefix"] + "1", "tenant": tenant, "status": demo["final"]}]:
                raise RuntimeError(f"{tenant}/{demo['id']}: connection pool did not recover after regrant")
        if native_audit(tenants[tenant]) != before:
            raise RuntimeError(f"{tenant}: rolled-back operation appeared as committed")
        print(f"PASS {tenant}: withdrawal aborted Léa's pending update while Paul's connection stayed live", flush=True)
        verify_agent(tenants[tenant], tenant)
        verify_sharing(tenants[tenant], tenant)


NETWORK_CHECK = """
import concurrent.futures, json, socket, sys
import psycopg2
local, forbidden = map(json.loads, sys.argv[1:3])
dbname, databases = sys.argv[3], json.loads(sys.argv[4])
with psycopg2.connect(host='127.0.0.1', port=15432, user='app', dbname=dbname,
                      sslmode='disable', connect_timeout=3) as db, db.cursor() as cur:
    for target in databases + ['rootcx']:
        cur.execute("SELECT has_database_privilege(session_user, %s, 'CONNECT')", (target,))
        if cur.fetchone()[0] != (target == dbname):
            raise RuntimeError('Unexpected cross-application database privilege')
for host in local:
    with socket.create_connection((host, 6432), timeout=3): pass

try:
    psycopg2.connect(host=local[0], port=6432, user='nx_expenses_lea', dbname='notes',
                     sslmode='require', connect_timeout=3)
except psycopg2.OperationalError as exc:
    if 'certificat' not in str(exc).lower(): raise
else:
    raise RuntimeError('Gateway accepted a session without the connector certificate')

def blocked(endpoint):
    try:
        with socket.create_connection(endpoint, timeout=2): pass
    except (TimeoutError, ConnectionRefusedError):
        return
    raise RuntimeError(f'unexpected TCP connection to fixture endpoint {endpoint}')
with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
    list(pool.map(blocked, forbidden))
print(f'certified SQL gateway reachable, uncertified SQL denied, {len(forbidden)} direct/foreign paths blocked')
"""

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kubeconfig", required=True)
    parser.add_argument("--context", required=True)
    args = parser.parse_args()
    verify(args.kubeconfig, args.context)
