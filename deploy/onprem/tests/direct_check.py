"""Local operator's independent checks of the native HTTPS boundary and durable authority."""
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import time
from uuid import UUID, uuid4

from profile import APPS, Profile
from framework_check import raw, until

SERVICES = "/api/v1/native/pooled/expenses/services"


def restored(profile, token):
    for app in APPS:
        path = "/api/v1/native/pooled/" + app["id"] + "/services"
        result = profile.t.api(path, {"op":"direct"}, token)
        assert result["direct"] == 200 and result["application"] == app["id"]


def resume(t, original, withdrawn):
    # Simulate redelivery of a persisted snapshot after its original HTTP
    # context has gone. A replacement installation invalidates the old mandate.
    exec_id = str(uuid4())
    t.sql(f"""
        BEGIN;
        INSERT INTO rootcx_system.workflow_executions
          (id,workflow_id,app_id,status,run_as_user_id,graph,direct_grant)
        SELECT '{exec_id}',workflow_id,app_id,'running',run_as_user_id,graph,direct_grant
        FROM rootcx_system.workflow_executions WHERE id='{UUID(original)}';
        UPDATE rootcx_system.workflow_executions SET lease_msg_id=(SELECT pgmq.send('jobs',
          jsonb_build_object('kind','workflow_manual','app_id',app_id,'user_id',run_as_user_id,
                             'payload',jsonb_build_object('execution_id',id))))
        WHERE id='{exec_id}';
        COMMIT;
    """)
    expected = "failed" if withdrawn else "succeeded"
    until(lambda:t.sql(f"SELECT status FROM rootcx_system.workflow_executions WHERE id='{exec_id}'")==expected,
          "unexpected durable workflow outcome: "+expected, 30)
    if withdrawn:
        assert t.sql(f"SELECT error FROM rootcx_system.workflow_executions WHERE id='{exec_id}'") == "workflow delegation withdrawn"
        assert t.sql(f"SELECT count(*) FROM rootcx_system.workflow_node_runs WHERE execution_id='{exec_id}'") == "0"


def transport(p):
    # Exercise the actual service from the same container with and without
    # client authentication. The server certificate is verified in both cases.
    p.run("exec","deploy/rx-expenses","-c","app","--","python3","-B","-c", """
import http.client
import ssl

def post(cert):
    ctx = ssl.create_default_context(cafile="/direct/ca.crt")
    if cert:
        ctx.load_cert_chain("/direct/tls.crt", "/direct/tls.key")
    conn = http.client.HTTPSConnection("api.direct.rootcx.internal", 9443, context=ctx, timeout=4)
    try:
        conn.request("POST","/v1/tools/describe_app")
        return conn.getresponse().status
    finally:
        conn.close()

assert post(True) == 403
try:
    post(False)
except ssl.SSLError as exc:
    assert exc.reason in ("TLSV13_ALERT_CERTIFICATE_REQUIRED","SSLV3_ALERT_HANDSHAKE_FAILURE"), exc.reason
else:
    raise AssertionError("an application certificate is required")
""")


def check(p):
    transport(p)
    t = p.t
    admin = p.refresh_token().read_text()
    run = uuid4().hex[:8]
    users = [t.invite(name+run, admin) for name in ("lea-", "paul-")]
    role = "direct-service-"+run
    t.api("/api/v1/roles", {"name":role,"permissions":["app:expenses:files:read:own","app:expenses:files:write:own",
        "app:assistant:invoke","tool:mutate_data","tool:list_actions"]}, admin)

    def assign(person, name, grant=True):
        t.api("/api/v1/roles/"+("assign" if grant else "revoke"),
              {"userId":person["user"]["id"],"role":name},admin)

    for person in users:
        assign(person, "pooled-expenses-edit")
        assign(person, role)
    lea, paul = (u["accessToken"] for u in users)

    def call(token, op, **args):
        return t.api(SERVICES, {"op":op, **args},token)

    assert call(lea,"direct")["direct"] == 403
    assign(users[0],"direct-reader")
    assert call(lea,"direct")["direct"] == 200
    assert call(lea,"otherTool")["direct"] == 403
    assert t.api("/api/v1/native/pooled/expenses/op",{"op":"direct"},lea)["direct"] == 403
    with ThreadPoolExecutor(max_workers=1) as pool:
        actor = UUID(users[0]["user"]["id"])
        def change_during_call(grant):
            pending = pool.submit(call,lea,"direct",pause=2.5)
            until(lambda:t.sql(f"SELECT count(*) FROM pooled.http_audit WHERE actor='{actor}' AND route LIKE '/api/v1/native/pooled/%' AND finished_at IS NULL")!="0",
                  "missing in-flight native request", 2)
            time.sleep(0.35)
            assign(users[0],"direct-reader",grant)
            assert pending.result()["direct"] == 403
        change_during_call(False)
        change_during_call(True)
    assert call(lea,"direct")["direct"]==200

    assert call(lea,"direct",pause=7.1)["direct"] == 403
    content = ("invoice-"+run).encode()
    upload = b'--rcx\r\nContent-Disposition: form-data; name="file"; filename="invoice.txt"\r\nContent-Type: text/plain\r\n\r\n'+content+b'\r\n--rcx--\r\n'
    status, payload = raw(t,"POST","/api/v1/apps/expenses/storage/upload",lea,upload,"multipart/form-data; boundary=rcx")
    assert status == 201
    fid = str(UUID(json.loads(payload)["file_id"]))
    assert call(lea,"file",fileId=fid)["sha256"] == hashlib.sha256(content).hexdigest()
    assert call(paul,"file",fileId=fid)["direct"] == 404

    row = t.api("/api/v1/apps/expenses/collections/notes",{"owner_id":users[0]["user"]["id"],
                "note_no":"direct-"+run,"body":"intact","tenant":p.ns},admin)
    note = str(UUID(row["id"]))
    analysis = call(lea,"agent",message="analyze "+note, repeat=True)
    assert analysis["direct"] == 200 and analysis["service"]["response"] == "analysis-complete", analysis
    assert analysis["retry"]["direct"] == 403
    assert call(lea,"agent",message=note)["service"]["response"] == "denied"
    assert t.sql(f"SELECT body FROM expenses.notes WHERE id='{note}'") == "intact"
    assign(users[0],role,False)
    assert call(lea,"agent",message=note)["direct"] == 403
    assert call(lea,"file",fileId=fid)["direct"] == 403

    policy = json.loads((p.private/"expenses-operator.json").read_text())
    wid = policy["POST services"]["workflows"][0]
    request = str(uuid4())
    assert str(UUID(wid)) == wid
    wf_app = t.sql(f"SELECT app_id FROM rootcx_system.workflows WHERE id='{wid}'")
    path = "/api/v1/workflows/" + wid
    graph = {"nodes":[{"id":"start","kind":{"type":"trigger","trigger":"manual"},"params":{},"position":[0,0]},
                      {"id":"inspect","kind":{"type":"tool","toolName":"describe_app"},
                       "params":{"app":"expenses"},"position":[1,0]}],
             "edges":[{"from":"start","to":"inspect","fromOutput":0}]}
    t.api(path,{"graph":graph},admin,method="PUT")
    def count():
        return int(t.sql(f"SELECT count(*) FROM rootcx_system.workflow_executions WHERE workflow_id='{wid}'"))
    baseline = count()
    # Core masks workflows from callers who cannot access them.
    assert call(lea,"workflow",workflowId=wid,requestId=request)["direct"] == 404
    assert count() == baseline
    grants = "/api/v1/cross-app/grants"
    gid = t.api(grants,{"consumerApp":wf_app,"providerApp":"expenses","entity":"notes",
                        "actions":["read"],"fields":["body"]},admin)["id"]
    grant = grants + "/" + str(UUID(gid))
    assert t.api(grant+"/approve",{},admin)["status"] == "active"
    result = call(admin,"workflow",workflowId=wid,requestId=request,repeat=True)
    assert result["direct"] == result["retry"]["direct"] == 202, result
    exec_id = str(UUID(result["service"]["executionId"]))
    assert result["retry"]["service"]["executionId"] == exec_id
    assert call(admin,"workflow",workflowId=wid,requestId=request)["service"]["executionId"] == exec_id
    until(lambda:t.sql(f"SELECT status FROM rootcx_system.workflow_executions WHERE id='{exec_id}'")=="succeeded",
          "delegated workflow did not run")
    assert t.sql(f"""SELECT count(*) FROM pooled.http_audit c JOIN pooled.http_audit p ON c.parent_trace=p.trace
                      WHERE c.execution='{exec_id}' AND c.actor=p.actor AND c.status=202""")=="3"
    assert t.sql(f"""SELECT count(*) FROM rootcx_system.workflow_executions WHERE workflow_id='{wid}' AND id='{exec_id}'
                   AND direct_key IS NOT NULL AND direct_grant->>'app'='expenses'
                   AND NOT (direct_grant->'ceiling' ? '*')""")=="1"
    assert count() == baseline + 1
    assert t.sql(f"SELECT count(*) FROM rootcx_system.workflow_node_runs WHERE execution_id='{exec_id}' AND node_id='inspect' AND status='succeeded'") == "1"
    projection = t.sql(f"SELECT output::text FROM rootcx_system.workflow_node_runs WHERE execution_id='{exec_id}' AND node_id='inspect'")
    assert '"body"' in projection and '"owner_id"' not in projection and '"note_no"' not in projection
    graph["nodes"][1]["kind"]["toolName"] = "mutate_data"
    graph["nodes"][1]["params"] = {"app":"expenses","entity":"notes","action":"update","id":note,"data":{"body":"changed"}}
    try:
        t.api(path,{"graph":graph},admin,method="PUT")
        assert call(admin,"workflow",workflowId=wid,requestId=str(uuid4()))["direct"] == 403
        assert count() == baseline + 1
        assert t.sql(f"SELECT body FROM expenses.notes WHERE id='{note}'") == "intact"
        # Resume the captured graph even though the live graph has since changed.
        resume(t, exec_id, False)
        t.sql("""UPDATE pooled.direct_policies p SET revision=gen_random_uuid()
                 FROM rootcx_system.app_installations i WHERE i.id=p.installation AND i.app_id='expenses'""")
        resume(t, exec_id, True)
    finally:
        t.api(grant+"/revoke",{},admin)
        graph["nodes"][1].update(kind={"type":"tool","toolName":"describe_app"},params={"app":"expenses"})
        t.api(path,{"graph":graph},admin,method="PUT")
    return {"tenant":p.ns, "client_certificate_required":True,"certificate_without_delegation_denied":True,
            "denied_undeclared_route":True, "denied_unlisted_tool":True,
            "expired_delegation_denied":True, "revoked_during_request":True, "new_grant_did_not_expand_request":True,
            "file_bytes_checked":True, "peer_file_refused":True, "agent_analysis":True,
            "agent_write_denied":True, "agent_repeat_denied":True,
            "workflow_owner_enforced":True,"workflow_read_tool_succeeded":True,"workflow_field_projection_checked":True,
            "workflow_mutation_refused_before_queue":True,"workflow_http_attempts":3, "unique_workflow_executions":1,
            "resumed_snapshot":True,"revoked_snapshot_failed_before_first_node":True}


def verify(state):
    return [check(Profile(state,ns)) for ns in ("rootcx-poc-a","rootcx-poc-b")]
