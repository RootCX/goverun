"""Exercise the same launch and provisioning routes as the platform installer."""
import json
import secrets
import subprocess
from uuid import UUID


def verify_launch(tenant, ns):
    operator = tenant.operator_token()
    lea = tenant.invite("lea", operator)
    paul = tenant.invite("paul", operator)
    principal = str(UUID(lea["user"]["id"]))
    target = "/api/v1/apps/expenses/native-executions"
    login = "nx_check_" + secrets.token_hex(10)

    def denied(path, body, token, expected=403):
        status, _ = tenant.api_response(path, body, token)
        if status != expected:
            raise RuntimeError(f"{ns}: expected {expected} for {path}, got {status}")

    ingress = "/api/v1/native/apps/expenses/notes"
    if tenant.api_response(ingress)[0] != 401:
        raise RuntimeError(f"{ns}: anonymous ingress request admitted")
    denied("/api/v1/native/shared", {"login": "nx_expenses_lea", "provider": "expenses", "entity": "notes"}, lea["accessToken"])
    # Normal legacy multipart upload must be rejected before the archive is
    # read, including for the operator. No executable fixture is needed.
    program = """
import json, sys, urllib.request, urllib.error
token = json.load(sys.stdin)
boundary = 'rootcx-native-acceptance'
body = ('--' + boundary + '\\r\\nContent-Disposition: form-data; name="file"; filename="backend.tar.gz"'
        + '\\r\\nContent-Type: application/gzip\\r\\n\\r\\n\\r\\n--' + boundary + '--\\r\\n').encode()
request = urllib.request.Request('http://127.0.0.1:9100/api/v1/apps/expenses/deploy', data=body,
    headers={'Authorization': 'Bearer ' + token, 'Content-Type': 'multipart/form-data; boundary=' + boundary})
try:
    with urllib.request.urlopen(request, timeout=5) as response: print(response.status)
except urllib.error.HTTPError as error:
    print(error.code)
"""
    upload = subprocess.check_output(tenant.kubectl + ["exec", "-i", "deploy/core", "-c", "sql-gateway",
        "--", "python3", "-c", program], input=json.dumps(operator), text=True, timeout=10)
    if upload.strip() != "403":
        raise RuntimeError(f"{ns}: legacy code upload was not closed at admission")
    denied(target + "/tickets", {}, None, 401)
    ticket = tenant.api(target + "/tickets", {}, lea["accessToken"])["ticket"]
    body = {"ticket": ticket, "expectedPrincipal": principal, "appLogin": login}
    denied(target, body, lea["accessToken"])
    denied(target, {**body, "expectedPrincipal": paul["user"]["id"]}, operator)
    denied(target.replace("expenses", "support"), body, operator)
    assignment = {"userId": principal, "role": "expenses-reviewer"}
    tenant.api("/api/v1/roles/revoke", assignment, operator)
    try:
        if tenant.api_response(ingress, token=lea["accessToken"])[0] != 403:
            raise RuntimeError(f"{ns}: revoked caller still routed to an app")
        denied(target + "/tickets", {}, lea["accessToken"])
        denied(target, body, operator)
    finally:
        tenant.api("/api/v1/roles/assign", assignment, operator)

    # Reissuing a ticket invalidates the first without creating another binding.
    fresh = tenant.api(target + "/tickets", {}, lea["accessToken"])["ticket"]
    denied(target, body, operator)
    body["ticket"] = fresh
    execution = tenant.api(target, body, operator)["execution"]
    denied(target, body, operator)
    actual = tenant.sql(f"""
        SELECT e.login, e.principal, i.app_id, e.expires_at BETWEEN now() AND now() + interval '15 minutes'
        FROM rootcx_system.native_executions e JOIN rootcx_system.app_installations i ON i.id=e.installation
        WHERE e.app_login='{login}';
    """)
    if actual != f"{execution}|{principal}|expenses|t":
        raise RuntimeError(f"{ns}: issued authority differs from authenticated actor or installation")
    print(f"PASS {ns}: Core issued one bounded execution to the authenticated actor and reserved workload", flush=True)
