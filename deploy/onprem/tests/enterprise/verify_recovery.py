import json
import subprocess
import sys
import time
from pathlib import Path
from profile import Profile

from direct_check import restored
from qualify import sample

state = Path(sys.argv[1])
a = Profile(state, "rootcx-poc-a")
p = Profile(state, "rootcx-poc-restore")
before = sample(a)
after = sample(p)
print("matched", sorted(k for k in before if before[k] == after[k]), flush=True)
assert before == after
for query in [
    "SELECT string_agg(plan, ',' ORDER BY applied_at) FROM rootcx_system.orm_revisions WHERE app_id='claims'",
    "SELECT md5(string_agg(to_jsonb(t)::text,'' ORDER BY id)) FROM claims.expenses t",
]:
    source = a.t.sql(query)
    assert source and source == p.t.sql(query)
assert p.t.sql("SELECT rootcx_system.orm_enabled('claims')") == "f"
assert p.t.sql("SELECT rolcanlogin FROM pg_roles WHERE rolname='gv_owner_claims'") == "f"
assert p.t.sql("""
    SELECT NOT (rolcanlogin OR rolinherit OR rolsuper OR rolbypassrls OR rolcreaterole OR rolcreatedb OR rolreplication)
        AND shobj_description(oid, 'pg_authid') = 'Goverun protected projection'
        AND NOT has_column_privilege(rolname,'recovery_probe.statements','private','SELECT')
        FROM pg_roles WHERE rolname='goverun_protected_reader'
""") == "t"
assert p.t.sql("""
    SET ROLE goverun_protected_reader;
    SELECT balance FROM recovery_probe.statements;
""") == "17"
tasks = "SELECT count(*),md5(string_agg(to_jsonb(t)::text,'' ORDER BY id)) FROM tasks.tasks t"
assert a.t.sql(tasks) == p.t.sql(tasks)
assert p.t.sql("show cron.launch_active_jobs") == "off"
volatile_tables = (
    "pooled.web_sessions",
    "pooled.web_tickets",
    "pooled.direct_leases",
    "pooled.context",
    "pooled.requests",
    "rootcx_system.auth_nonces",
    "rootcx_system.sessions",
    "rootcx_system.oidc_state",
    "rootcx_system.magic_link_tokens",
)
for table in volatile_tables:
    assert p.t.sql("SELECT count(*) FROM " + table) == "0", table
assert p.t.sql("SELECT count(*) FROM pooled.http_audit WHERE finished_at IS NULL") == "0"
assert p.t.sql("SELECT count(*) FROM pg_largeobject_metadata") == a.t.sql(
    "SELECT count(*) FROM pg_largeobject_metadata"
)
start = time.monotonic()
subprocess.run(
    p.h
    + [
        "upgrade",
        "rootcx",
        str(p.tenant_chart),
        "--reuse-values",
        "--set",
        "maintenance=false",
        "--wait",
        "--timeout",
        "3m",
    ],
    check=True,
)
p.run("rollout", "status", "deploy/core", "--timeout=140s")
assert p.t.api_response("/api/v1/roles", token=a.t.operator_token())[0] == 401
admin = p.t.operator_token()
restored(p, admin)
started = round(time.monotonic() - start, 2)
assert (
    p.t.sql("""SELECT count(*) FROM pg_roles WHERE
    shobj_description(oid,'pg_authid')='RootCX native workload' AND rolcanlogin""")
    == "4"
)
assert p.t.sql("SELECT rolcanlogin FROM pg_roles WHERE rolname='pool_travel_ledger'") == "f"
assert p.t.sql("SELECT count(*) FROM travel_ledger.notes WHERE body='confirmed'") == "1"
assert p.t.api_response("/api/v1/native/pooled/travel_ledger/op", {"op": "list"}, admin)[0] == 403
p.operate("revoke", "support")
assert p.t.sql("SELECT rolcanlogin FROM pg_roles WHERE rolname='pool_support'") == "f"
assert p.t.api_response("/api/v1/native/pooled/support/services", {"op": "direct"}, admin)[0] == 403
p.operate(
    "deploy",
    a.private / "support",
    "--chart",
    p.app_chart,
    "--token-file",
    p.refresh_token(),
    "--direct-policy",
    a.private / "support-operator.json",
)
restored(p, p.t.operator_token())
assert p.t.sql("SELECT rolcanlogin FROM pg_roles WHERE rolname='pool_support'") == "t"
assert p.t.sql("SELECT rolcanlogin FROM pg_roles WHERE rolname='pool_travel_ledger'") == "f"
data = json.loads((state / "restore.json").read_text())
data.update(
    hash_checks=after,
    tasks=p.t.sql(tasks),
    startup_seconds=started,
    disabled_app_data_preserved=True,
    orm_revision_and_data_verified=True,
    disabled_app_denied=True,
    revoke_and_redeploy=True,
    old_credentials_rejected=True,
    volatile_tables_empty=len(volatile_tables),
    restored_direct_apps=3,
    protected_projection_restored=True,
)
(state / "restore-checked.json").write_text(json.dumps(data, indent=2))
