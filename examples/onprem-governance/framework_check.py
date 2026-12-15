"""Exercise native app data and platform services on the same tenant using real HTTP and PostgreSQL."""
import argparse
import base64
import hashlib
import hmac
from urllib.parse import urlencode
import json
from pathlib import Path
import subprocess
import time
from uuid import UUID, uuid4

from tenant import Tenant
from verify import TENANTS, local_target

NOTES = "/api/v1/apps/expenses/collections/notes"
AGENT = "/api/v1/apps/assistant/agent/invoke"
WF = "/api/v1/workflows"

# Keep tokens, webhook URLs and provider credentials on stdin and out of diagnostic messages.
HTTP = """
import base64
import hashlib
import hmac,http.client,json,sys
port,method,path,token,content_type,body,extra=json.load(sys.stdin)
con=http.client.HTTPConnection("127.0.0.1",port,timeout=12)
headers={"Content-Type":content_type,**extra}
if token: headers["Authorization"]="Bearer "+token
con.request(method,path,base64.b64decode(body) if body is not None else None,headers)
r=con.getresponse()
data=r.read()
print(json.dumps([r.status,base64.b64encode(data).decode()]))
"""


def raw(t, method, path, token=None, data=None, kind="application/json", port=9100, headers=None):
    body = base64.b64encode(data).decode() if data is not None else None
    proc = subprocess.check_output(t.kubectl + ["exec","-i","deploy/core","-c","sql-gateway","--","python3","-c",HTTP],
                                   input=json.dumps([port,method,path,token,kind,body,headers or {}]),text=True,timeout=22)
    code, response = json.loads(proc)
    return code,base64.b64decode(response)


def delivery(t, path, key, payload, timestamp=None):
    stamp = str(int(time.time()) if timestamp is None else timestamp)
    data = json.dumps(payload,sort_keys=True).encode()
    signature = hmac.new(key.encode(),stamp.encode()+b"."+data,hashlib.sha256).hexdigest()
    return raw(t,"POST",path,data=data,headers={"x-webhook-timestamp":stamp,"x-webhook-signature":signature})[0]


def until(test, why, timeout=16):
    deadline = time.monotonic()+timeout
    while time.monotonic()<deadline:
        value = test()
        if value:
            return value
        time.sleep(0.25)
    raise AssertionError(why)


def check(t, tenant, foreign, admin, released=False):
    ingress = "/api/v1/native/pooled/expenses/op" if released else "/expenses"
    ingress_port = 9100 if released else 9300
    run = uuid4().hex[:8]
    lea,paul = (t.invite(name+run,admin) for name in ("lea","paul"))
    uid, token = lea["user"]["id"], lea["accessToken"]
    peer, peer_token = paul["user"]["id"], paul["accessToken"]
    passed = []
    def assign(subject, role, grant=True):
        t.api("/api/v1/roles/"+("assign" if grant else "revoke"),{"userId":subject,"role":role},admin)
    def role(name,permissions):
        name += "-"+run
        t.api("/api/v1/roles",{"name":name,"permissions":permissions},admin)
        return name
    def native(user, **body):
        code,data=raw(t,"POST",ingress,user,json.dumps(body).encode(),port=ingress_port)
        assert code==200, ("native HTTP",code)
        return json.loads(data)
    for subject in (uid,peer):
        assign(subject,"pooled-expenses-edit")
    mine,other=(t.api(NOTES,{"note_no":run+label,"body":"open","owner_id":subject,"tenant":tenant},admin)["id"]
                for label,subject in (("lea",uid),("paul",peer)))
    assert native(token,op="list")["rows"]==[run+"lea"]
    assert native(peer_token,op="list")["rows"]==[run+"paul"]

    agent_rights = ["app:assistant:invoke","tool:mutate_data","tool:call_action","app:expenses:invoke","app:expenses:notes.read.own","app:expenses:notes.update.own"]
    t.api("/api/v1/roles/app:assistant:agent",{"permissions":agent_rights},admin,method="PATCH")
    invoker=role("invoke-agent",["app:assistant:invoke","tool:mutate_data","tool:call_action"])
    assign(uid,invoker)
    assert t.api_response(AGENT,{"message":other},peer_token)[0]==403
    assert t.api(AGENT,{"message":other},token)["response"]=="denied"
    assert t.api(AGENT,{"message":mine},token)["response"]=="reviewed"
    agent_uid=t.sql("SELECT id FROM rootcx_system.users WHERE email='agent+assistant@localhost'")
    assert t.sql(f"SELECT count(*) FROM rootcx_system.audit_log WHERE operation='UPDATE' AND record_id='{mine}' AND actor_uid='{UUID(agent_uid)}' AND delegator_uid='{UUID(uid)}'")=="1"
    assert t.api(NOTES+"/"+other,token=admin)["body"]=="open"
    def native_agent(record):
        return t.api(AGENT,{"message":"native-review "+record},token)["response"]
    assert native_agent(mine)=="reviewed"
    assert native_agent(other)=="denied"
    # A FIFO pool may hand the next caller a different backend. Check every
    # returned projection until the human reuses this exact agent connection.
    pid=int(t.sql(f"SELECT backend FROM pooled.commands WHERE method='review' AND target='{mine}' AND subject='{uid}' AND actor='{agent_uid}' AND pooled.applied(trace)"))
    for _ in range(32):
        human=native(token,op="list")
        assert human["rows"]==[run+"lea"]
        if int(human["pid"])==pid:
            break
    else:
        raise AssertionError("human never reused the agent's SQL session")
    assert t.api(NOTES+"/"+mine,token=token)["body"]=="Native-agent-reviewed"
    assign(uid,"pooled-expenses-edit",False)
    assign(uid,"pooled-expenses-own")
    assert native_agent(mine)=="denied"
    assign(uid,"pooled-expenses-edit")
    assign(uid,"pooled-expenses-own",False)
    t.api("/api/v1/roles/app:assistant:agent",{"permissions":agent_rights[:-1]},admin,method="PATCH")
    assert t.api(AGENT,{"message":mine},token)["response"]=="denied"
    assert native_agent(mine)=="denied"
    t.api("/api/v1/roles/app:assistant:agent",{"permissions":agent_rights},admin,method="PATCH")
    assign(peer,invoker)
    session=str(uuid4())
    assert t.api(AGENT,{"message":"new","session_id":session},token)["response"]=="invalid note"
    assert t.api_response(AGENT,{"message":"new","session_id":session},peer_token)[0]==404
    assign(peer,invoker,False)
    assign(uid,invoker,False)
    assert t.api_response(AGENT,{"message":mine},token)[0]==403
    passed.append("agent tool: human and agent ceilings, owned row, foreign row, audit actor/delegator, both withdrawals")

    passed.append("agent call_action -> native SQLAlchemy, same backend PID as human; delegated audit and both live permission ceilings")
    passed.append("agent conversation is bound to the employee")

    for app,entity,ref,field in [("expenses","notes","note_no","body"),("procurement","requests","reference","status"),("support","tickets","reference","status")]:
        if app!="expenses":
            assign(uid,"pooled-"+app+"-edit")
            record=t.api(f"/api/v1/apps/{app}/collections/{entity}",{ref:run,field:"new","tenant":tenant,"owner_id":uid},admin)["id"]
        else:
            record=mine
        queue=f"/api/v1/apps/{app}/jobs"
        jid=t.api(queue,{"payload":{"target":record,"value":"queued-"+run}},token)["msg_id"]
        until(lambda:t.sql(f"SELECT count(*) FROM pooled.commands WHERE queue_id={int(jid)} AND target='{UUID(record)}' AND subject='{uid}' AND pooled.applied(trace)")=="1","queued ORM business effect: "+app)
        assert any(j["msg_id"]==jid for j in t.api(queue+"?archived=true",token=token))
        code,visible=t.api_response(queue+"?archived=true",token=peer_token)
        assert code==403 or (code==200 and all(j["msg_id"]!=jid for j in visible))
    passed.append("pgmq job delivered via each real ORM, durable business audit and owner-only queue payloads")

    cronrole=role("cron",["app:expenses:cron.write","app:expenses:cron.trigger","app:expenses:cron.read"])
    assign(uid,cronrole)
    real_crons="/api/v1/apps/expenses/crons"
    schedule=t.api(real_crons,{"name":"native-"+run,"schedule":"1 seconds","payload":{"target":mine,"value":"scheduled-"+run}},token)
    until(lambda:t.api(NOTES+"/"+mine,token=token)["body"]=="scheduled-"+run,"scheduled native ORM did not run",30)
    assert t.api_response(real_crons+"/"+schedule["id"]+"/trigger",{},peer_token)[0]==403
    assert t.api_response(real_crons+"/"+schedule["id"],token=token,method="DELETE")[0] in (200,204)
    passed.append("pg_cron -> pgmq -> native ORM under the schedule owner")

    def workflow(trigger, params=None, owner=token):
        graph={"nodes":[{"id":"t","kind":{"type":"trigger","trigger":trigger},"params":params or {},"position":[0,0]},
                        {"id":"s","kind":{"type":"control","control":"set"},"params":{"fields":{"ok":True}},"position":[1,0]}],
               "edges":[{"from":"t","to":"s","fromOutput":0}]}
        wid=t.api(WF,{"name":trigger+"-"+run,"graph":graph},owner)["id"]
        return str(UUID(wid))

    def enable(wid,on=True,owner=token):
        return t.api(WF+"/"+wid,{"enabled":on},owner,method="PUT")

    def succeeded(wid):
        return t.sql(f"SELECT count(*) FROM rootcx_system.workflow_executions WHERE workflow_id='{wid}' AND run_as_user_id='{uid}' AND status='succeeded'")!="0"

    manual=workflow("manual")
    enable(manual)
    assert t.api_response(WF+"/"+manual+"/run",{},peer_token)[0]==404
    assert t.api_response(WF+"/"+manual+"/executions",token=foreign)[0]==401
    assert t.api_response(WF+"/"+manual+"/webhook",{})[0]==404
    assert t.sql(f"SELECT rootcx_system.has_permission('{uid}', 'tool:invoke_agent')")=="f"
    t.api(WF+"/"+manual+"/run",{},token)
    until(lambda:succeeded(manual),"manual execution with owner")
    passed.append("manual workflow and run visibility scoped to its owner and tenant")
    # A workflow is a consumer installation. Its owner needs both the tool
    # right and access to the target data; the provider approves the projection.
    graph={"nodes":[{"id":"t","kind":{"type":"trigger","trigger":"manual"},"params":{},"position":[0,0]},
                    {"id":"edit","kind":{"type":"tool","toolName":"mutate_data"},
                     "params":{"app":"expenses","entity":"notes","action":"update","id":mine,"data":{"body":"workflow-"+run}},"position":[1,0]}],
           "edges":[{"from":"t","to":"edit","fromOutput":0}]}
    wid=str(UUID(t.api(WF,{"name":"edit-"+run,"graph":graph},token)["id"]))
    wfapp=t.sql(f"SELECT app_id FROM rootcx_system.workflows WHERE id='{wid}'")
    grants="/api/v1/cross-app/grants"
    gid=t.api(grants,{"consumerApp":wfapp,"providerApp":"expenses","entity":"notes",
                      "actions":["read","update"],"fields":["body"],"writeFields":["body"]},admin)["id"]
    grant=grants+"/"+str(UUID(gid))
    assert t.api(grant+"/approve",{},admin)["status"]=="active"
    mutation=role("workflow-write",["tool:mutate_data"])
    assign(uid,mutation)
    enable(wid)
    def business_run(expected):
        eid=str(UUID(t.api(WF+"/"+wid+"/run",{},token)["executionId"]))
        until(lambda:t.sql(f"SELECT status FROM rootcx_system.workflow_executions WHERE id='{eid}'")==expected,
              "workflow expected "+expected,22)
    business_run("succeeded")
    assert t.api(NOTES+"/"+mine,token=token)["body"]=="workflow-"+run
    assert native(token,op="write",target=mine,value="before-revoke")["changed"]==1
    t.api(grant+"/revoke",{},admin)
    business_run("failed")
    assert t.api(NOTES+"/"+mine,token=token)["body"]=="before-revoke"
    assign(uid,mutation,False)
    enable(wid,False)
    passed.append("workflow tool -> provider collection after explicit grant; revoked grant stops subsequent writes")

    webhook=workflow("webhook")
    enable(webhook)
    hook_path=WF+"/"+webhook+"/webhook"
    rotate=WF+"/"+webhook+"/webhook-key"
    assert t.api_response(rotate,{},peer_token)[0]==404
    assert raw(t,"POST",hook_path,data=b"{}")[0]==403
    old=t.api(rotate,{},token)["signingKey"]
    key=t.api(rotate,{},token)["signingKey"]
    event={"reference":run}
    timestamp=int(time.time())
    assert delivery(t,hook_path,old,event)==403
    assert delivery(t,hook_path,key,event,timestamp-600)==403
    for _ in range(2):
        assert delivery(t,hook_path,key,event,timestamp)==200
    until(lambda:succeeded(webhook),"declared inbound webhook execution")
    assert t.sql(f"SELECT count(*) FROM rootcx_system.workflow_deliveries WHERE workflow_id='{webhook}'")=="1"
    assert t.sql(f"SELECT count(*) FROM rootcx_system.workflow_executions WHERE workflow_id='{webhook}'")=="1"
    enable(webhook,False)
    assert t.api_response(WF+"/"+webhook+"/webhook",{})[0]==404
    passed.append("declared workflow webhook dispatched through pgmq as owner, disabled hook refused")
    passed.append("workflow HMAC, rotation and freshness; repeating one signed delivery enqueues exactly once")

    owner=t.invite("webhook-owner",admin)["user"]["id"]
    assert t.sql(f"SELECT rootcx_system.has_permission(\'{UUID(owner)}\', \'app:expenses:notes.update\')")=="f", "webhook fixture has collection-wide update"
    resource=t.api(NOTES,{"note_no":"hook-"+run,"body":"open","owner_id":owner,"tenant":tenant},admin)["id"]
    route="/api/v1/apps/expenses/webhooks"
    hook_id=next(x["id"] for x in t.api(route,token=admin) if x["name"]=="review-note")
    rotate=route+"/"+str(UUID(hook_id))+"/rotate"
    assert t.api_response(rotate,{},peer_token)[0]==403
    registration=t.api(rotate,{},admin)
    path,key=registration["path"],registration["signingKey"]
    event={"target":resource,"value":"signed-"+run}
    assert raw(t,"POST",path,data=json.dumps(event).encode())[0]==403
    assert delivery(t,path,key,event)==200
    assert t.api(NOTES+"/"+resource,token=admin)["body"]==event["value"]
    assert t.sql(f"SELECT count(*) FROM pooled.commands WHERE method='onReview' AND subject='{UUID(owner)}' AND target='{UUID(resource)}' AND pooled.applied(trace)")=="1"
    assert delivery(t,path,key,{"target":other,"value":"refused"})==403
    assign(owner,"pooled-expenses-edit",False)
    assert delivery(t,path,key,event)==403
    assign(owner,"pooled-expenses-edit")
    passed.append("signed app webhook through native SQLAlchemy, live owner rights and independent audit")
    cron=workflow("schedule",{"schedule":"1 seconds"})
    enable(cron)
    until(lambda:succeeded(cron),"pg_cron schedule executing through pgmq",30)
    enable(cron,False)
    assert t.sql(f"SELECT count(*) FROM rootcx_system.cron_schedules WHERE payload->>'workflow_id'='{cron}'")=="0"
    passed.append("real pg_cron schedule started under its owner, ran through pgmq and was unscheduled")

    hook=workflow("recordChange",{"app":"expenses","entity":"notes","operation":"UPDATE"})
    watcher=role("watch",["app:expenses:notes.read"])
    assign(uid,watcher)
    enable(hook)
    assert native(peer_token,op="write",target=other,value="observed")["changed"]==1
    until(lambda:succeeded(hook),"ORM update did not reach record-change workflow")
    assign(uid,watcher,False)
    before=t.sql(f"SELECT count(*) FROM rootcx_system.workflow_executions WHERE workflow_id='{hook}'")
    assert native(peer_token,op="write",target=other,value="private")["changed"]==1
    # Use a permitted event as a processing barrier on the same queue.
    assert native(token,op="write",target=mine,value="allowed")["changed"]==1
    until(lambda:int(t.sql(f"SELECT count(*) FROM rootcx_system.workflow_executions WHERE workflow_id='{hook}' AND status='succeeded'"))>int(before),"own record event missing")
    assert t.sql(f"SELECT count(*) FROM rootcx_system.workflow_executions WHERE workflow_id='{hook}' AND trigger_data::text LIKE '%private%'")=="0"
    enable(hook,False)
    passed.append("native SQLAlchemy write triggered Core hook; withdrawn collection-wide read stopped peer events")

    files=role("files",["app:expenses:storage.write","app:expenses:storage.read"])
    assign(uid,files)
    prefix="/api/v1/apps/expenses/storage/"
    content=("private-"+run).encode()
    upload=b"--rcx\r\nContent-Disposition: form-data; name=\"file\"; filename=\"proof.txt\"\r\nContent-Type: text/plain\r\n\r\n"+content+b"\r\n--rcx--\r\n"
    code,response=raw(t,"POST",prefix+"upload",token,upload,"multipart/form-data; boundary=rcx")
    assert code==201, ("storage upload",code)
    fid=str(UUID(json.loads(response)["file_id"]))
    assert raw(t,"GET",prefix+fid,token)==(200,content)
    assert raw(t,"GET",prefix+fid,peer_token)[0]==403 and raw(t,"GET",prefix+fid,foreign)[0]==401
    assign(uid,files,False)
    assert raw(t,"GET",prefix+fid,token)[0]==403
    passed.append("storage bytes, app permission, tenant separation and live revocation")

    ownfiles=role("own-files",["app:expenses:files:write:own","app:expenses:files:read:own"])
    for subject in (uid,peer): assign(subject,ownfiles)
    assert raw(t,"GET",prefix+fid,token)==(200,content)
    assert raw(t,"GET",prefix+fid,peer_token)[0]==404
    assert raw(t,"DELETE",prefix+fid,peer_token)[0]==404
    assert raw(t,"DELETE",prefix+fid,token)[0]==200
    passed.append("owner-scoped file bytes and deletion with two employees in one app")

    agent_file=role("agent-file",["app:assistant:files:write:own","app:assistant:files:read:own","app:assistant:invoke"])
    for subject in (uid,peer): assign(subject,agent_file)
    code,response=raw(t,"POST","/api/v1/apps/assistant/storage/upload",token,upload,"multipart/form-data; boundary=rcx")
    assert code==201
    attachment={"message":"new","file_ids":[str(UUID(json.loads(response)["file_id"]))]}
    assert t.api(AGENT,attachment,token)["response"]=="invalid note"
    assert t.api_response(AGENT,attachment,peer_token)[0]==404
    for subject in (uid,peer): assign(subject,agent_file,False)
    passed.append("agent attachment admission checks the file owner's permission before issuing its transfer URL")

    bucket="private-"+run
    buckets="/api/v1/storage/buckets"
    t.api(buckets,{"name":bucket,"public":False},admin)
    prefix="/api/v1/storage/objects/"+bucket
    bucket_role=role("bucket",["storage:"+bucket+":read","storage:"+bucket+":write","storage:"+bucket+":delete"])
    assign(uid,bucket_role)
    code,response=raw(t,"POST",prefix+"/upload",token,upload,"multipart/form-data; boundary=rcx")
    assert code==201, ("private bucket upload",code)
    obj=prefix+"/"+str(UUID(json.loads(response)["id"]))
    assert raw(t,"GET",obj,token)==(200,content) and raw(t,"GET",obj,peer_token)[0]==403
    assert raw(t,"GET",obj,foreign)[0]==401
    assign(uid,bucket_role,False)
    assert raw(t,"GET",obj,token)[0]==403
    assert raw(t,"DELETE",obj,admin)[0]==200
    passed.append("platform private bucket bytes, bucket-specific permissions, cross-tenant rejection and live withdrawal")

    oidc="/api/v1/auth/oidc"
    provider={"id":"local","displayName":"Qualification","issuerUrl":"http://127.0.0.1:9340",
              "clientId":"rootcx-qualification","defaultRole":"pooled-expenses-own"}
    t.api(oidc+"/providers",provider,admin)
    def exchange(endpoint):
        status,body=raw(t,"GET",endpoint,port=9340)
        assert status==200
        return t.api_response(oidc+"/token-exchange",{"providerId":"local","idToken":json.loads(body)})
    assert exchange("/other-client")[0]==401
    status,creds=exchange("/employee")
    assert status==200, ("OIDC token exchange",status)
    oidc_token=creds["accessToken"]
    oidc_user=t.sql("SELECT id FROM rootcx_system.users WHERE email='oidc-user@poc.invalid'")
    ref="sso-"+run
    t.api(NOTES,{"note_no":ref,"body":"oidc","owner_id":str(UUID(oidc_user)),"tenant":tenant},admin)
    assert ref in native(oidc_token,op="list")["rows"] and run+"paul" not in native(oidc_token,op="list")["rows"]
    assign(oidc_user,"pooled-expenses-empty")
    assign(oidc_user,"pooled-expenses-own",False)
    assert native(oidc_token,op="list")["rows"]==[]
    assign(oidc_user,"pooled-expenses-own")
    assign(oidc_user,"pooled-expenses-empty",False)
    passed.append("OIDC discovery and RS256 token exchange via loopback issuer; JWT audience and native row rights")

    assert t.api_response("/api/v1/onboarding/status",token=foreign)[0]==401
    assert t.api_response("/api/v1/onboarding/status",token=token)[0]==200
    assert raw(t,"GET","/api/v1/apps/expenses/logs",peer_token)[0]==403
    passed.append("authenticated onboarding and app-scoped worker log access")

    servers="/api/v1/mcp-servers"
    server={"name":"fixture","autoStart":True,"transport":{"type":"stdio","command":"/opt/rootcx/resources/bun","args":["/qualification/mcp.mjs"]}}
    assert t.api_response(servers,server,peer_token)[0]==403
    started=t.api(servers,server,admin)
    assert started["status"]=="running" and "fixture_echo" in str(started["tools"]), "MCP discovery"
    tool="tool:fixture_echo"
    assign(uid,invoker)
    right=role("mcp",[tool])
    assign(uid,right)
    t.api("/api/v1/roles/app:assistant:agent",{"permissions":agent_rights+[tool]},admin,method="PATCH")
    assert t.api(AGENT,{"message":"local-mcp"},token)["response"]=="qualification"
    assign(uid,right,False)
    assert t.api(AGENT,{"message":"local-mcp"},token)["response"]=="denied"
    t.api("/api/v1/roles/app:assistant:agent",{"permissions":agent_rights},admin,method="PATCH")
    assign(uid,invoker,False)
    t.api(servers+"/fixture/stop",{},admin)
    passed.append("operator-managed stdio MCP server, tool discovery, delegated agent invocation and permission withdrawal")

    svc=t.api("/api/v1/service-accounts",{"slug":"fixture-"+run},admin)["id"]
    credentials="/api/v1/service-accounts/"+svc+"/credentials"
    key=t.api(credentials,{"name":"local"},admin)["key"]
    def client_credentials():
        return raw(t,"POST","/api/v1/auth/token",data=urlencode({"grant_type":"client_credentials","client_id":svc,"client_secret":key}).encode(),kind="application/x-www-form-urlencoded")
    assign(svc,"pooled-expenses-edit")
    code,response=client_credentials()
    assert code==200
    service_token=json.loads(response)["access_token"]
    assert native(service_token,op="list")["rows"]==[]
    service_row=t.api(NOTES,{"note_no":"svc"+run,"body":"open","owner_id":svc,"tenant":tenant},admin)["id"]
    assert native(service_token,op="write",target=service_row,value="by-service")["changed"]==1
    assert native(service_token,op="write",target=mine,value="by-service")["changed"]==0
    t.api("/api/v1/service-accounts/"+svc+"/disable",{},admin)
    assert raw(t,"POST",ingress,service_token,b'{"op":"list"}',port=ingress_port)[0]==401
    assert client_credentials()[0]==401
    passed.append("service account client-credentials, owner-only ORM data and immediate disable")
    service=json.loads(subprocess.check_output(t.kubectl+["get","service","core","-o","json"],text=True))
    address=service["spec"]["clusterIP"]
    # The SQL gateway is a positive control from the very same application pod.
    probe="""
import socket,sys
with socket.create_connection((sys.argv[1],6432),timeout=3): pass
try:
    with socket.create_connection((sys.argv[1],9100),timeout=2): pass
except (TimeoutError,ConnectionRefusedError):
    sys.exit(0)
raise SystemExit("unexpected direct platform API route")
"""
    subprocess.run(t.kubectl+["exec",("deploy/rx-expenses" if released else "deploy/notes-pool"),"-c","app","--","python3","-c",probe,address],check=True)
    return {"tenant":tenant,"checks":passed,
            "native_outbound":{"sql_gateway":"reachable","general_core_http":"blocked",
                               "coverage":"Platform-service calls originate at Core's authenticated API; the native pod has no generic outbound capability broker."}}


def verify(state, released=False):
    base=local_target(str(state/"kubeconfig"),"kind-"+(state/"name").read_text().strip())
    tenants=[Tenant(base+["-n",ns]) for ns in TENANTS]
    admins=[t.operator_token() for t in tenants]
    peers=[t.invite("peer-"+uuid4().hex[:8],a)["accessToken"] for t,a in zip(tenants,admins)]
    return [check(t,ns,peers[1-i],admins[i],released) for i,(ns,t) in enumerate(zip(TENANTS,tenants))]


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--state",type=Path,required=True)
    p.add_argument("--output",type=Path)
    args=p.parse_args()
    report=json.dumps(verify(args.state),indent=2)+"\n"
    if args.output: args.output.write_text(report)
    print(report)
