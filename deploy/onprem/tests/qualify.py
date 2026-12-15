"""Exercise the installed release through real Core/ORM entry points in local kind."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from uuid import uuid4

from profile import APPS, CONNECTOR, CORE_IMAGE, DEMO, IMAGE_FILE, ROOT, Profile, image
import direct_check
import framework_check
import framework_mcp_check
import pooled_check


def record(state,key,result):
    path=state/(key+".json")
    tmp=path.with_suffix(".tmp")
    tmp.write_text(json.dumps(result,indent=2)+"\n")
    tmp.replace(path)


def load(state):
    return pooled_check.verify(state,released=True)


def framework(state):
    return {"scenarios":framework_check.verify(state,released=True),"oauth_mcp":framework_mcp_check.verify(state)}


def sample(p):
    t=p.t
    return {k:t.sql(query) for k,query in {
        "notes":"SELECT md5(coalesce(string_agg(to_jsonb(n)::text,'' ORDER BY id),'')) FROM expenses.notes n",
        "procurement":"SELECT md5(coalesce(string_agg(to_jsonb(n)::text,'' ORDER BY id),'')) FROM procurement.requests n",
        "support":"SELECT md5(coalesce(string_agg(to_jsonb(n)::text,'' ORDER BY id),'')) FROM support.tickets n",
        "roles":"SELECT md5(coalesce(string_agg(to_jsonb(r)::text,'' ORDER BY user_id,role),'')) FROM rootcx_system.rbac_assignments r",
        "audit":"SELECT md5(coalesce(string_agg(to_jsonb(a)::text,'' ORDER BY id),'')) FROM rootcx_system.audit_log a WHERE table_schema IN ('expenses','travel_ledger','procurement','support')",
        "rows":"SELECT count(*) FROM expenses.notes","audit_rows":"SELECT count(*) FROM rootcx_system.audit_log WHERE table_schema IN ('expenses','travel_ledger','procurement','support')"
    }.items()}


def fourth(state):
    p=Profile(state,"rootcx-poc-a")
    admin=p.refresh_token().read_text()
    uid,token=(lambda u:(u["user"]["id"],u["accessToken"]))(p.t.invite("traveller-"+uuid4().hex[:8],admin))
    app="travel_ledger"
    folder=DEMO/"packages/travel-ledger"
    manifest=json.loads((folder/"manifest.json").read_text())
    work=json.loads((folder/"workload.json").read_text())
    work.update(image=image("rootcx-travel:qualification-1"))
    work["collections"][0].update(insert=["owner_id","note_no","tenant","body"],delete=True)
    p.app_tls(app)
    p.workload(app,manifest,work)
    # A tenant may host ordinary SQL-only apps alongside direct API clients.
    p.run("exec","deploy/rx-travel-ledger","-c","app","--","python3","-B","-c","""
import os, socket
assert "ROOTCX_DIRECT_URL" not in os.environ and not os.path.exists("/direct/tls.key")
with socket.create_connection(("gateway.rootcx.internal",6432),timeout=3):
    pass
try:
    socket.create_connection(("gateway.rootcx.internal",9443),timeout=2).close()
except (TimeoutError,ConnectionRefusedError):
    pass
else:
    raise AssertionError("an application without a policy reached the delegated port")
""")
    grants=["app:travel_ledger:invoke","app:travel_ledger:notes.read.own","app:travel_ledger:notes.update.own","app:travel_ledger:notes.create.own","app:travel_ledger:notes.delete.own"]
    role="travel-editor-"+uuid4().hex[:8]
    p.t.api("/api/v1/roles",{"name":role,"permissions":grants},admin)
    p.t.api("/api/v1/roles/assign",{"userId":uid,"role":role},admin)
    pid=lambda:p.t.api("/api/v1/native/pooled/travel_ledger/op",{"op":"list"},token)
    row=p.t.api("/api/v1/apps/travel_ledger/collections/notes",{"owner_id":uid,"note_no":role,"tenant":p.ns,"body":"created"},admin)
    assert pid()["rows"]==[role]
    p.t.api("/api/v1/native/pooled/travel_ledger/op",{"op":"write","target":row["id"],"value":"confirmed"},token)
    assert p.t.sql(f"SELECT body FROM travel_ledger.notes WHERE id='{row['id']}'")=="confirmed"
    assert p.t.sql("SELECT has_column_privilege('pool_travel_ledger','travel_ledger.receipts','internal_memo','SELECT')")=="f"
    peer=p.t.invite("peer-"+uuid4().hex[:8],admin)["user"]["id"]
    native="/api/v1/native/pooled/travel_ledger/op"
    owned=p.t.api(native,{"op":"create","owner":uid,"reference":"disposable"},token)["id"]
    assert p.t.api_response(native,{"op":"create","owner":peer,"reference":"ineligible"},token)[0]==403
    foreign=p.t.api("/api/v1/apps/travel_ledger/collections/notes",{"owner_id":peer,"note_no":"peer","tenant":p.ns,"body":"open"},admin)["id"]
    assert p.t.api(native,{"op":"remove","target":foreign},token)["changed"]==0
    assert p.t.api(native,{"op":"remove","target":owned},token)["changed"]==1
    assert p.t.sql(f"SELECT count(*) FROM rootcx_system.audit_log WHERE operation IN ('INSERT','DELETE') AND record_id='{owned}' AND actor_uid='{uid}'")=="2"
    manifest["version"]="1.1.0"
    manifest["dataContract"][1]["fields"].append({"name":"cost_centre","type":"text"})
    work["collections"][0]["update"]=[]
    p.workload(app,manifest,work,p.refresh_token())
    assert p.t.sql("SELECT count(*) FROM information_schema.columns WHERE table_schema='travel_ledger' AND table_name='receipts' AND column_name='cost_centre'")=="1"
    assert p.t.sql("SELECT has_column_privilege('pool_travel_ledger','travel_ledger.notes','body','UPDATE')")=="f"
    assert pid()["rows"]==[role]
    p.operate("revoke",app)
    assert p.t.api_response("/api/v1/native/pooled/travel_ledger/op",{"op":"list"},token)[0]==403
    assert p.t.sql("SELECT rolcanlogin FROM pg_roles WHERE rolname='pool_travel_ledger'")=="f"
    assert p.t.sql(f"SELECT body FROM travel_ledger.notes WHERE id='{row['id']}'")=="confirmed"
    return {"app":app,"no_policy_no_credentials_or_direct_port":True,"initial":"1.0.0","upgraded":"1.1.0","owner_read":True,"audit_write":p.t.sql(
        f"SELECT count(*) FROM rootcx_system.audit_log WHERE table_schema='travel_ledger' AND record_id='{row['id']}' AND operation='UPDATE' AND actor_uid='{uid}'"),
        "owner_create_delete_audited":True,"foreign_owner_create_delete_denied":True,"sensitive_column_denied":True,"withdrawn_column_denied":True,"revoked_http":403,"sql_login_disabled":True,"data_preserved":True}


def recovery(state):
    p=Profile(state,"rootcx-poc-b"); dest=Profile(state,"rootcx-poc-restore")
    cert=state/"backup.crt";key=state/"backup.key"
    subprocess.run(["openssl","req","-new","-x509","-newkey","rsa:3072","-nodes","-days","1","-subj","/CN=Local recovery test",
                    "-keyout",str(key),"-out",str(cert)],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,check=True)
    def ops(profile,action,*args):
        cmd=[sys.executable,str(ROOT/"deploy/onprem/recovery.py"),"--kubeconfig",str(state/"kubeconfig"),"--context",p.ctx,"--namespace",profile.ns,action,*map(str,args)]
        return json.loads(subprocess.check_output(cmd,text=True).strip().splitlines()[-1])
    before=sample(p)
    health=state/"health.prom"
    ops(p,"metrics","--textfile",health)
    assert f'rootcx_tenant_ready_replicas{{tenant="{p.ns}",component="core"}} 1\n' in health.read_text()
    archive=state/"audit.cms"
    exported=ops(p,"audit","--certificate",cert,"--output",archive)
    stream=subprocess.check_output(["openssl","cms","-decrypt","-binary","-inform","DER","-recip",str(cert),"-inkey",str(key),"-in",str(archive)])
    audit=sum(json.loads(line).get("table_schema") in ("expenses","procurement","support","travel_ledger") for line in stream.splitlines())
    access=sum("route" in json.loads(line) for line in stream.splitlines())
    assert audit==int(before["audit_rows"]) and access>0
    backup=ops(p,"backup",state/"snapshot","--certificate",cert)
    assert before==sample(p)
    dest.run("create","namespace",dest.ns);dest.run("label","ns",dest.ns,"pod-security.kubernetes.io/enforce=restricted")
    dest.tls([a["id"] for a in APPS])
    for name in ("database","core-keys","rootcx-pool-users"): dest.apply("Secret",name,data={})
    values={"directApi":True,"localImages":not bool(IMAGE_FILE),"coreImage":CORE_IMAGE,"connectorImage":CONNECTOR,"maintenance":True,"coreStorage":"1Gi","postgresStorage":"1Gi"}
    subprocess.run(dest.h+["install","rootcx",str(dest.tenant_chart),"-f","-"],input=json.dumps(values),text=True,check=True)
    restored=ops(dest,"restore",state/"snapshot","--certificate",cert,"--key",key,"--tenant-chart",p.tenant_chart,"--workload-chart",p.app_chart)
    after=sample(dest)
    assert before==after,("restored business data, roles or audit differ",before,after)
    # Verify a pre-existing permission and concrete row after recovery.
    admin=dest.refresh_token().read_text()
    u=dest.t.invite("post-recovery-editor",admin);uid=u["user"]["id"]
    dest.t.api("/api/v1/roles/assign",{"userId":uid,"role":"pooled-expenses-edit"},admin)
    name="restored-"+uuid4().hex[:10]
    dest.t.api("/api/v1/apps/expenses/collections/notes",{"owner_id":uid,"note_no":name,"body":"restored","tenant":dest.ns},admin)
    assert dest.t.api("/api/v1/native/pooled/expenses/op",{"op":"list"},u["accessToken"])["rows"]==[name]
    direct_check.restored(dest, admin)
    assert dest.t.api(direct_check.SERVICES,{"op":"direct"},u["accessToken"])["direct"] == 403
    return {"direct_after_restore":True,"restricted_identity_denied_after_restore":True,"backup":backup,"restore":restored,"sha256_encrypted_audit":exported["sha256"],"audit_records_decoded":audit,"request_records_decoded":access,
            "source":before,"destination":after,"lost_rows_at_checkpoint":0,"restored_orm_owner_filter":True}


def upgrade(state):
    p=Profile(state,"rootcx-poc-release-upgrade")
    old="ghcr.io/rootcx/core@sha256:9955f8d61f00c0c16f8ce570c0a390d96675782b8d6b01553f0f469ea9883ea7"
    p.initialize(old,previous=True)
    admin=p.refresh_token().read_text()
    m=json.loads((DEMO/"apps/expenses/manifest.json").read_text())
    p.t.api("/api/v1/apps",m,admin)
    u=p.t.invite("owner",admin)
    role="upgrade-witness"
    p.t.api("/api/v1/roles",{"name":role,"permissions":["app:expenses:notes.read.own","app:expenses:invoke"]},admin)
    p.t.api("/api/v1/roles/assign",{"userId":u["user"]["id"],"role":role},admin)
    root="/api/v1/apps/expenses/collections/notes"
    row=p.t.api(root,{"owner_id":u["user"]["id"],"note_no":"before-upgrade","tenant":p.ns,"body":"preserved"},admin)
    check=lambda:p.t.api(root+"/"+row["id"],token=u["accessToken"])["body"]=="preserved"
    assert check()
    cert=p.private/"recovery.crt";key=p.private/"recovery.key"
    subprocess.run(["openssl","req","-new","-x509","-newkey","rsa:3072","-nodes","-days","1","-subj","/CN=Local upgrade recovery","-keyout",str(key),"-out",str(cert)],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,check=True)
    backup=p.private/"rollback"
    def recover_cmd(target,action,*extra):
        cmd=[sys.executable,str(ROOT/"deploy/onprem/recovery.py"),"--kubeconfig",str(state/"kubeconfig"),"--context",target.ctx,"--namespace",target.ns,action,str(backup),"--certificate",str(cert),*map(str,extra)]
        return json.loads(subprocess.check_output(cmd,text=True).strip().splitlines()[-1])
    checkpoint=recover_cmd(p,"backup")
    def advance():
        subprocess.run(p.h+["upgrade","rootcx",str(p.tenant_chart),"--reuse-values","--set-string","coreImage="+CORE_IMAGE,"--wait","--timeout","4m"],check=True)
        assert p.t.sql("SELECT version FROM pooled.version")=="1" and check()
    advance()
    dest=Profile(state,"rootcx-poc-rolled-back")
    dest.run("create","namespace",dest.ns);dest.run("label","ns",dest.ns,"pod-security.kubernetes.io/enforce=restricted")
    dest.tls()
    for name in ("database","core-keys","rootcx-pool-users"): dest.apply("Secret",name,data={})
    vals={"localImages":not bool(IMAGE_FILE),"coreImage":old,"connectorImage":CONNECTOR,"maintenance":True,"coreStorage":"1Gi","postgresStorage":"1Gi"}
    subprocess.run(dest.h+["install","rootcx",str(dest.tenant_chart),"-f","-"],input=json.dumps(vals),text=True,check=True)
    rollback=recover_cmd(dest,"restore","--key",key,"--tenant-chart",p.tenant_chart,"--workload-chart",p.app_chart)
    p=dest
    assert check()
    advance()
    return {"previous_image":old,"current_image":CORE_IMAGE,"previous_record_read_with_same_token":True,
            "installed_schema_revision":1,"restore_previous_checkpoint_and_reupgrade":True,"checkpoint":checkpoint,"rollback":rollback}


def rotation(state):
    p=Profile(state,"rootcx-poc-a")
    admin=p.refresh_token().read_text(); u=p.t.invite("rotation-"+uuid4().hex[:8],admin)
    p.t.api("/api/v1/roles/assign",{"userId":u["user"]["id"],"role":"pooled-expenses-edit"},admin)
    label="rotate-"+uuid4().hex[:8]
    row=p.t.api("/api/v1/apps/expenses/collections/notes",{"owner_id":u["user"]["id"],"note_no":label,"body":"before","tenant":p.ns},admin)
    def visible():
        return p.t.api("/api/v1/native/pooled/expenses/op",{"op":"list"},u["accessToken"])["rows"]==[label]
    assert visible()
    src=p.private/"gateway.crt"
    fingerprint=lambda:hashlib.sha256(src.read_bytes()).hexdigest()
    before=fingerprint()
    peers=["core"]+["rx-"+a["id"].replace("_","-") for a in APPS]
    def direct_fingerprints():
        return {peer:hashlib.sha256((p.private/(peer+"-direct.crt")).read_bytes()).hexdigest() for peer in peers}
    direct_before=direct_fingerprints()
    # Rotate all workload/server leaves under the operator's existing tenant CA.
    p.tls([a["id"] for a in APPS])
    assert before!=fingerprint()
    direct_after=direct_fingerprints()
    assert all(direct_before[peer]!=direct_after[peer] for peer in peers)
    for deploy in ["postgres","core"]+["rx-"+a["id"] for a in APPS]:
        p.run("rollout","restart","deploy/"+deploy)
        p.run("rollout","status","deploy/"+deploy,"--timeout=3m")
    assert visible()
    t0=time.monotonic()
    prior=p.run("get","pod","-l","component=postgres","-o","jsonpath={.items[0].metadata.uid}")
    t=p.t
    pod=p.run("get","pod","-l","component=postgres","-o","jsonpath={.items[0].metadata.name}")
    p.run("delete","pod",pod,"--wait=true")
    p.run("rollout","status","deploy/postgres","--timeout=3m")
    framework_check.until(lambda: t.api_response("/api/v1/native/pooled/expenses/op",{"op":"list"},u["accessToken"])[0]==200,
                          "application recovery after database restart",100)
    assert visible()
    assert p.run("get","pod","-l","component=postgres","-o","jsonpath={.items[0].metadata.uid}")!=prior
    assert t.sql(f"SELECT body FROM expenses.notes WHERE id='{row['id']}'")=="before"
    direct_check.restored(p, p.refresh_token().read_text())
    return {"direct_after_rotation":True,"direct_leaf_before_sha256":direct_before,"direct_leaf_after_sha256":direct_after,
            "gateway_leaf_before_sha256":before,"gateway_leaf_after_sha256":fingerprint(),"rotated_tenant_and_three_application_identities":True,
            "database_pod_replaced":True,"seconds_to_first_success":round(time.monotonic()-t0,2),"confirmed_row_losses":0}


CASES={"direct":direct_check.verify,"upgrade":upgrade,"rotation":rotation,"load":load,"framework":framework,"fourth":fourth,"recovery":recovery}
if __name__=="__main__":
    os.umask(0o077)
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("case",choices=CASES);parser.add_argument("state",type=Path)
    args=parser.parse_args()
    result=CASES[args.case](args.state)
    record(args.state,args.case,result)
    print(args.case+" passed")
