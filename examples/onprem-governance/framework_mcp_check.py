"""Verify RootCX as an MCP server with audience-bound tokens from the local OIDC issuer."""
import json
import subprocess
from uuid import UUID, uuid4

from framework_check import raw
from tenant import Tenant
from verify import local_target, TENANTS

# Keep the bearer and the transient MCP session inside the local test client.
CLIENT = """
import http.client,json,sys
token,record=json.load(sys.stdin)
session=None
def request(method,params,number=None):
    global session
    message={"jsonrpc":"2.0","method":method,"params":params}
    if number is not None: message["id"]=number
    headers={"Authorization":"Bearer "+token,"Content-Type":"application/json",
             "Accept":"application/json, text/event-stream","Host":"localhost"}
    if session: headers["Mcp-Session-Id"]=session
    conn=http.client.HTTPConnection("127.0.0.1",9100,timeout=10)
    try:
        conn.request("POST","/mcp",json.dumps(message).encode(),headers)
        response=conn.getresponse()
        session=response.getheader("mcp-session-id") or session
        if response.status==202: return {}
        if response.status!=200: raise RuntimeError(f"MCP {method} returned HTTP {response.status}")
        if "text/event-stream" in response.getheader("Content-Type",""):
            for line in response:
                if line.startswith(b"data:") and line[5:].strip():
                    value=json.loads(line[5:])
                    if value.get("id")==number: return value
            raise RuntimeError("MCP reply ended before result")
        return json.load(response)
    finally:
        conn.close()
handshake=request("initialize",{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"rootcx-qualification","version":"1"}},1)
assert "serverInfo" in handshake["result"]
request("notifications/initialized",{})
available={tool["name"] for tool in request("tools/list",{},2)["result"]["tools"]}
assert {"get_project_context","create_records"}<=available
project=request("tools/call",{"name":"get_project_context","arguments":{}},3)
assert "result" in project and not project["result"].get("isError"), "missing project context"
response=request("tools/call",{"name":"create_records","arguments":{"appId":"expenses","entity":"notes","records":[record]}},4)
result=response.get("result",{})
failure="error" in response or result.get("isError",False)
print(json.dumps({"created":not failure,"tools":len(available)}))
"""


def check(t, namespace, admin):
    status, metadata = raw(t,"GET","/.well-known/oauth-protected-resource/mcp")
    assert status == 200
    resource=json.loads(metadata)["resource"]
    status, token = raw(t,"GET","/employee",port=9340)
    assert status == 200
    principal = json.loads(token)
    def exchange(scope):
        value=t.api("/api/v1/auth/oidc/token-exchange",
                    {"providerId":"local","idToken":principal,"audience":resource,"scope":scope})
        return value["accessToken"]
    read=exchange("mcp:read")
    write=exchange("mcp:read mcp:write")
    owner=str(UUID(t.sql("SELECT id FROM rootcx_system.users WHERE email='oidc-user@poc.invalid'")))
    run=uuid4().hex[:8]
    role="mcp-writer-"+run
    t.api("/api/v1/roles",{"name":role,"permissions":["app:expenses:notes.create"]},admin)
    assignment={"userId":owner,"role":role}
    def create(bearer,label):
        ref=run+"-"+label
        record={"tenant":namespace,"note_no":ref,"body":"MCP qualification","owner_id":owner}
        output=subprocess.check_output(t.kubectl+["exec","-i","deploy/core","-c","sql-gateway","--","python3","-c",CLIENT],
                                       text=True,input=json.dumps([bearer,record]),timeout=22)
        result=json.loads(output)
        count=int(t.sql(f"SELECT count(*) FROM expenses.notes WHERE note_no='{ref}' AND owner_id='{owner}'"))
        assert count==int(result["created"]), "MCP reply differs from PostgreSQL"
        return result
    assert t.sql(f"SELECT rootcx_system.has_permission('{owner}', 'app:expenses:notes.create')")=="f", "OIDC fixture already has create permission"
    t.api("/api/v1/roles/assign",assignment,admin)
    try:
        assert not create(read,"read")["created"], "read scope allowed a write"
        positive=create(write,"write")
        assert positive["created"], "scoped MCP tool did not commit"
    finally:
        t.api("/api/v1/roles/revoke",assignment,admin)
    assert not create(write,"revoked")["created"], "MCP ignored live RBAC withdrawal"
    return {"tenant":namespace,"advertised_tools":positive["tools"],"scopes_and_live_rbac":True}


def verify(state):
    base=local_target(str(state/"kubeconfig"),"kind-"+(state/"name").read_text().strip())
    results=[]
    for namespace in TENANTS:
        tenant=Tenant(base+["-n",namespace])
        results.append(check(tenant,namespace,tenant.operator_token()))
    return results
