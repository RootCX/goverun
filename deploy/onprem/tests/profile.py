"""Fixtures for the released charts. All mutations require the private kind kubeconfig."""
import argparse
import base64
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
from uuid import UUID

ROOT=Path(__file__).resolve().parents[3]
DEMO=ROOT/"examples/onprem-governance"
sys.path.insert(0,str(DEMO))
from tenant import Tenant
from verify import local_target

APPS=json.loads((DEMO/"chart/files/apps.json").read_text())
IMAGE_FILE=os.environ.get("ROOTCX_TEST_IMAGES")
IMAGES=json.loads(Path(IMAGE_FILE).read_text()) if IMAGE_FILE else {}

def image(tag): return IMAGES[tag] if IMAGE_FILE else tag

CORE_IMAGE=image("rootcx-onprem-core:qualification-6")
CONNECTOR=image("rootcx-sql-connector:qualification-1")


class Profile:
    def __init__(self,state,ns):
        self.state,self.ns=state,ns
        self.ctx="kind-"+(state/"name").read_text().strip()
        self.base=local_target(str(state/"kubeconfig"),self.ctx)
        self.k=self.base+["-n",ns]
        self.h=["helm","--kubeconfig",str(state/"kubeconfig"),"--kube-context",self.ctx,"-n",ns]
        self.t=Tenant(self.k)
        self.private=state/ns
        self.private.mkdir(mode=0o700,parents=True,exist_ok=True)
        self.cli=str(Path(os.environ.get("ROOTCX_TEST_CLI",str(ROOT/"target/debug/rootcx"))).resolve())
        self.tenant_chart, = state.glob("goverun-[0-9]*.tgz")
        self.app_chart, = state.glob("goverun-workload-[0-9]*.tgz")

    def run(self,*args,body=None):
        return subprocess.check_output(self.k+list(args),input=body,text=True).strip()

    def apply(self,kind,name,**fields):
        # server-side apply avoids writing a second copy of secret material to annotations
        self.run("apply","--server-side","--field-manager=rootcx-test","-f","-",body=json.dumps({
            "apiVersion":"v1","kind":kind,"metadata":{"name":name},**fields}))

    def cert(self,name,cn,sans,uses,ca=None):
        p=self.private; ca=ca or p
        def ssl(*args):
            subprocess.run(["openssl",*args],cwd=p,check=True,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        key_opts = ("-sha256", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-pkeyopt", "ec_param_enc:named_curve")
        if not (ca/"ca.key").exists():
            ssl("req","-x509",*key_opts,"-nodes","-days","2","-subj","/CN="+self.ns,
                "-addext","subjectKeyIdentifier=hash","-addext","basicConstraints=critical,CA:TRUE","-addext","keyUsage=critical,keyCertSign,cRLSign","-keyout",str(ca/"ca.key"),"-out",str(ca/"ca.crt"))
        ssl("req","-new",*key_opts,"-nodes","-subj","/CN="+cn,"-keyout",name+".key","-out",name+".csr")
        (p/(name+".ext")).write_text("basicConstraints=critical,CA:FALSE\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid:always\nkeyUsage=critical,digitalSignature\nextendedKeyUsage="+uses+"\nsubjectAltName="+",".join("DNS:"+s for s in sans)+"\n")
        ssl("x509","-req","-sha256","-in",name+".csr","-CA",str(ca/"ca.crt"),"-CAkey",str(ca/"ca.key"),"-set_serial","0x"+secrets.token_hex(16),
            "-days","1","-extfile",name+".ext","-out",name+".crt")
        files={"ca.crt":(ca/"ca.crt").read_text(),"tls.crt":(p/(name+".crt")).read_text(),"tls.key":(p/(name+".key")).read_text()}
        if name=="ingress-client":
            ssl("pkcs12","-export","-in",name+".crt","-inkey",name+".key",
                "-certpbe","AES-256-CBC","-keypbe","AES-256-CBC","-macalg","SHA256","-passout","pass:","-out","client.p12")
            self.apply("Secret",name,data={"ca.crt":base64.b64encode(files["ca.crt"].encode()).decode(),
                "client.p12":base64.b64encode((p/"client.p12").read_bytes()).decode()})
        else: self.apply("Secret",name,data={k:base64.b64encode(v.encode()).decode() for k,v in files.items()})

    def direct_cert(self, app=None):
        # This CA cannot issue SQL client credentials.
        ca = self.private/"direct-ca"
        ca.mkdir(exist_ok=True, mode=0o700)
        name = "rx-"+app.replace("_","-")+"-direct" if app else "core-direct"
        host = app.replace("_","-") if app else "api"
        self.cert(name, host, [host+".direct.rootcx.internal"], "clientAuth" if app else "serverAuth", ca)

    def tls(self,apps=()):
        self.direct_cert()
        for name,cn,sans,usage in [
            ("gateway","gateway",["gateway.rootcx.internal"],"serverAuth"),
            ("postgres-tls","postgres",["postgres."+self.ns+".svc"],"serverAuth"),
            ("ingress-client","core-ingress",["core-ingress.workload.invalid"],"clientAuth")]:
            self.cert(name,cn,sans,usage)
        for app in apps: self.app_tls(app)

    def app_tls(self,app):
        if app in {item["id"] for item in APPS}:
            self.direct_cert(app)
        self.cert("rx-"+app.replace("_","-")+"-tls","pool_"+app,["pool-"+app.replace("_","-")+".workload.invalid"],"serverAuth,clientAuth")

    def initialize(self, core_image=CORE_IMAGE, previous=False):
        self.run("create","namespace",self.ns)
        self.run("label","ns",self.ns,"pod-security.kubernetes.io/enforce=restricted")
        self.tls()
        self.apply("Secret","database",stringData={"password":secrets.token_hex(32)})
        self.apply("Secret","core-keys",stringData={"jwt":secrets.token_hex(32),"master":secrets.token_hex(32)})
        self.apply("Secret","rootcx-pool-users",data={"users":""})
        vals={"localImages":not bool(IMAGE_FILE),"coreImage":core_image,"connectorImage":CONNECTOR,"coreStorage":"1Gi","postgresStorage":"1Gi"}
        vals["directApi"] = not previous
        if previous:
            self.apply("ConfigMap","qa-assistant",data={key:(DEMO/"apps/review-agent"/key).read_text() for key in ["agent.json","index.ts"]})
            vals["assistantConfigMap"]="qa-assistant"
        subprocess.run(self.h+["install","rootcx",str(self.tenant_chart),"-f","-","--wait","--timeout","4m"],
                       input=json.dumps(vals),text=True,check=True)
        assert not self.run("get","deploy","-l","rootcx.io/workload","-o","name")
        if not previous: assert self.t.sql("SELECT count(*) FROM pooled.workloads")=="0"
        self.refresh_token()

    def refresh_token(self):
        dest=self.private/"token"
        dest.write_text(self.t.operator_token());dest.chmod(0o600)
        return dest

    def operate(self,*args):
        return subprocess.run([self.cli,"onprem","--kubeconfig",str(self.state/"kubeconfig"),"--context",self.ctx,"--namespace",self.ns,*map(str,args)],
                              check=True)

    def workload(self,app,manifest,work,token=None,policy=None):
        path=self.private/app
        path.mkdir(exist_ok=True)
        (path/"manifest.json").write_text(json.dumps(manifest));(path/"workload.json").write_text(json.dumps(work))
        extra = []
        if policy:
            filename = self.private/(app+"-operator.json")
            filename.write_text(json.dumps(policy))
            extra = ["--direct-policy", filename]
        self.operate("deploy",path,"--chart",self.app_chart,"--token-file",token or self.private/"token",*extra)

    def demos(self):
        admin=self.refresh_token().read_text()
        self.t.api("/api/v1/roles", {"name":"direct-reader","permissions":["tool:describe_app"]}, admin)
        for demo in APPS:
            admin=self.refresh_token().read_text()
            app,entity=demo["id"],demo["collection"]
            manifest=json.loads((DEMO/"apps"/app/"manifest.json").read_text())
            manifest["actions"]=[{"id":"review","name":"Review","description":"Review one owned item","inputSchema":{"type":"object"}}]
            methods=["review","@job"]; token=None
            if app=="expenses":
                installer=self.t.invite("webhook-owner",admin)
                uid=str(UUID(installer["user"]["id"]))
                self.t.api("/api/v1/roles",{"name":"fixture-installer","permissions":["admin:apps.install:expenses"]},admin)
                self.t.api("/api/v1/roles/assign",{"userId":uid,"role":"fixture-installer"},admin)
                token=self.private/"installer"; token.write_text(installer["accessToken"])
                manifest["webhooks"]=[{"name":"review-note","method":"onReview"}];methods.append("onReview")
            work={"image":image("rootcx-"+app+":qualification-2"),"collections":[{"entity":entity,
                "select":["id",demo["reference"],demo["field"],"tenant"],"update":[demo["field"]]}],
                "callbacks":[{"method":m,"entity":entity,"field":demo["field"]} for m in methods]}
            if app=="expenses": work["command"]=["python3","-B","/sample/pooled.py"]
            if app=="procurement": work["command"]=["node","/app/pooled.mjs"]
            self.app_tls(app)
            policy = {"POST services": {"permissions":["tool:describe_app"],"tools":["describe_app"]}}
            if app == "expenses":
                workflow = self.t.api("/api/v1/workflows", {"name":"delegated-review","graph":{
                    "nodes":[{"id":"start","kind":{"type":"trigger","trigger":"manual"},"params":{},"position":[0,0]},
                             {"id":"end","kind":{"type":"control","control":"set"},"params":{"fields":{"ok":True}},"position":[1,0]}],
                    "edges":[{"from":"start","to":"end","fromOutput":0}]}},admin)["id"]
                self.t.api("/api/v1/workflows/"+workflow,{"enabled":True},admin,method="PUT")
                policy["POST services"].update(files=True,agents=["assistant"],workflows=[workflow])
                policy["POST services"]["permissions"] += ["app:expenses:files:read:own","app:assistant:invoke"]
            self.workload(app,manifest,work,token,policy)
            admin=self.refresh_token().read_text()
            if app=="expenses":
                assert self.t.sql(f"SELECT rootcx_system.has_permission('{uid}','app:expenses:notes.update')")=="f"
                self.t.api("/api/v1/roles/revoke",{"userId":uid,"role":"fixture-installer"},admin)
            for role,rights in {"edit":["read.own","update.own"],"own":["read.own"],"all":["read"],"empty":[]}.items():
                self.t.api("/api/v1/roles",{"name":f"pooled-{app}-{role}","permissions":["app:"+app+":invoke"]+[f"app:{app}:{entity}."+r for r in rights]},admin)
        self.t.api("/api/v1/roles/assign",{"userId":uid,"role":"pooled-expenses-edit"},admin)

    def agents(self):
        out=subprocess.check_output(self.h+["template","fixtures",str(DEMO/"chart"),"--show-only","templates/agent.yaml","--set","pooledOrm=true,frameworkEnabled=true","--set-string","reviewAgentImage="+image("rootcx-review-agent:poc")],text=True)
        self.run("apply","-f","-",body=out)
        addr=str(ipaddress.ip_address(self.run("get","svc","review-agent","-o","jsonpath={.spec.clusterIP}")))
        self.apply("ConfigMap","qa-assistant",data={key:(DEMO/"apps/review-agent"/key).read_text().replace("@AGENT_SERVICE@",addr) for key in ["agent.json","index.ts"]})
        self.apply("ConfigMap","qualification-fixtures",data={key:(DEMO/"chart/files"/key).read_text() for key in ["mcp.mjs","oidc.mjs"]})
        subprocess.run(self.h+["upgrade","rootcx",str(self.tenant_chart),"--reuse-values","--set","assistantConfigMap=qa-assistant","--wait"],check=True)
        patch={"spec":{"template":{"spec":{"volumes":[{"name":"qa","configMap":{"name":"qualification-fixtures"}}],
            "containers":[{"name":"core","volumeMounts":[{"name":"qa","mountPath":"/qualification","readOnly":True}]},
            {"name":"oidc-fixture","image":image("rootcx-procurement:qualification-2"),"command":["node","/qualification/oidc.mjs"],
             "securityContext":{"runAsNonRoot":True,"allowPrivilegeEscalation":False,"readOnlyRootFilesystem":True,"capabilities":{"drop":["ALL"]}},
             "volumeMounts":[{"name":"qa","mountPath":"/qualification","readOnly":True}]}]}}}}
        self.run("patch","deploy","core","--patch-file=/dev/stdin",body=json.dumps(patch))
        self.run("rollout","status","deploy/core","--timeout=180s")


if __name__=="__main__":
    os.umask(0o077)
    parser=argparse.ArgumentParser()
    parser.add_argument("step",choices=["initialize","demos","agents"])
    parser.add_argument("state",type=Path)
    parser.add_argument("namespace")
    args=parser.parse_args()
    getattr(Profile(args.state,args.namespace),args.step)()
