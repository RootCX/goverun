"""Invoke the locally installed expense agent and verify the Core audit."""
import argparse
from uuid import UUID

from tenant import Tenant

INVOKE = "/api/v1/apps/assistant/agent/invoke"
NOTES = "/api/v1/apps/expenses/collections/notes"


def verify_agent(tenant, ns):
    operator = tenant.operator_token()
    lea = tenant.invite("lea", operator)
    paul = tenant.invite("paul", operator)
    uid = str(UUID(lea["user"]["id"]))
    canonical = tenant.api(NOTES, token=operator)
    ids = {row["note_no"]: str(UUID(row["id"])) for row in canonical}
    mine, other = ids["1"], ids["2"]
    initial_peer = next(row["body"] for row in canonical if row["id"] == other)

    def invoke(token, record):
        return tenant.api_response(INVOKE, {"message": record}, token)

    before = tenant.sql("SELECT coalesce(max(id),0) FROM rootcx_system.audit_log")
    if not before.isdigit():
        raise RuntimeError("Invalid audit position")
    if invoke(paul["accessToken"], other)[0] != 403:
        raise RuntimeError(f"{ns}: unauthorized human could invoke the agent")
    status, result = invoke(lea["accessToken"], other)
    if status != 200 or result.get("response") != "denied":
        raise RuntimeError(f"{ns}: foreign-row tool result was {status} {result}")
    status, result = invoke(lea["accessToken"], mine)
    if status != 200 or result.get("response") != "reviewed":
        raise RuntimeError(f"{ns}: delegated review did not complete ({status} {result})")
    assignment = {"userId": uid, "role": "expense-agent-invoker"}
    tenant.api("/api/v1/roles/revoke", assignment, operator)
    try:
        if invoke(lea["accessToken"], mine)[0] != 403:
            raise RuntimeError(f"{ns}: revoked invocation was admitted")
    finally:
        tenant.api("/api/v1/roles/assign", assignment, operator)

    after = {row["id"]: row["body"] for row in tenant.api(NOTES, token=operator)}
    if after != {mine: "Agent-reviewed", other: initial_peer}:
        raise RuntimeError(f"{ns}: incorrect records after delegated mutations")
    audit = tenant.sql(f"""
        SELECT a.record_id, u.email, a.delegator_uid FROM rootcx_system.audit_log a
        LEFT JOIN rootcx_system.users u ON u.id=a.actor_uid
        WHERE a.id>{before} AND a.table_schema='expenses' AND a.table_name='notes' AND a.operation='UPDATE'
    """)
    if audit != f"{mine}|agent+assistant@localhost|{uid}":
        raise RuntimeError(f"{ns}: committed mutation lacks the agent, responsible human or canonical row")
    print(f"PASS {ns}: expense agent reviewed Léa's note, refused Paul's row and lost invocation on withdrawal", flush=True)


if __name__ == "__main__":
    from verify import TENANTS, local_target
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--kubeconfig", required=True)
    parser.add_argument("--context", required=True)
    parser.add_argument("--tenant", choices=TENANTS, required=True)
    args = parser.parse_args()
    base = local_target(args.kubeconfig, args.context)
    verify_agent(Tenant(base + ["-n", args.tenant]), args.tenant)
