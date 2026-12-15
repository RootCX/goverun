"""One real installation grant, from the procurement ORM app through its connector."""
from uuid import UUID


def verify_sharing(tenant, ns):
    admin = tenant.operator_token()
    sessions = [tenant.invite(name, admin) for name in ("lea", "paul")]
    path = "/api/v1/native/apps/procurement/shared-notes"
    base = "/api/v1/cross-app/grants"
    before = tenant.api("/api/v1/cross-app/audit", token=admin)
    known = {row["id"] for row in before}

    def denied():
        if tenant.api_response(path, token=sessions[0]["accessToken"])[0] != 403:
            raise RuntimeError(f"{ns}: connector read a collection without an active grant")

    denied()
    grant = tenant.api(base, {"consumerApp": "procurement", "providerApp": "expenses", "entity": "notes",
        "actions": ["list"], "fields": ["note_no"], "reason": "Local purchase order reconciliation"}, admin)
    grant_id = str(UUID(grant["id"]))
    target = base + "/" + grant_id
    try:
        denied()
        active = tenant.api(target + "/approve", {}, admin)
        if active["status"] != "active":
            raise RuntimeError(f"{ns}: grant did not become active")
        for number, session in enumerate(sessions, 1):
            page = tenant.api(path, token=session["accessToken"])
            if page["total"] != 1 or len(page["data"]) != 1:
                raise RuntimeError(f"{ns}: shared page escaped the human row scope")
            row = page["data"][0]
            if row["note_no"] != str(number) or set(row) != set(active["fieldSnapshot"]):
                raise RuntimeError(f"{ns}: shared projection differs from the frozen grant")
    finally:
        tenant.api(target + "/revoke", {"reason": "Local reconciliation finished"}, admin)
    denied()
    log = [r for r in tenant.api("/api/v1/cross-app/audit", token=admin)
           if r["id"] not in known and r["consumerApp"] == "procurement" and r["providerApp"] == "expenses"]
    successful = [r for r in log if r["outcome"] == "success"]
    if {r["principalId"] for r in successful} != {s["user"]["id"] for s in sessions} or len(successful) != 2:
        raise RuntimeError(f"{ns}: shared reads lack the expected two human identities")
    for entry in successful:
        if entry["grantId"] != grant_id or entry["authorizationKind"] != "application_grant" or not any(
                start["outcome"] == "started" and start["correlationId"] == entry["correlationId"] for start in log):
            raise RuntimeError(f"{ns}: shared read lacks its grant or correlated start")
    if len([r for r in log if r["outcome"] == "denied"]) < 3:
        raise RuntimeError(f"{ns}: refused shared reads missing from Core audit")
    print(f"PASS {ns}: bound procurement executions received their own projected notes only during the approved grant", flush=True)
