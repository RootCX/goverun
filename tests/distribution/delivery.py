"""Exercise the published CLI with synthetic identities on a disposable kind tenant."""
from contextlib import contextmanager
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import signal
import tempfile
from urllib.parse import parse_qs, urlsplit
from uuid import UUID, uuid4

sys.path.insert(0,str(Path(__file__).resolve().parents[2]/"examples/onprem-governance"))
from tenant import Tenant


@contextmanager
def forward(client, port):
    with subprocess.Popen(client + ["port-forward","--address=127.0.0.1","service/core",":"+str(port)],
                          stdout=subprocess.PIPE, text=True) as proc:
        try:
            yield int(re.search(r"127[.]0[.]0[.]1:(\d+)",proc.stdout.readline())[1])
        finally:
            proc.terminate()


def sign_in(tenant, actor, home, port):
    # Simulate the IdP round trip with a single-use nonce for an actual test session.
    nonce = uuid4().hex
    fingerprint = hashlib.sha256(nonce.encode()).hexdigest()
    assert tenant.sql(f"""INSERT INTO rootcx_system.auth_nonces(nonce_hash,user_id,session_id)
        SELECT decode('{fingerprint}','hex'),user_id,id FROM rootcx_system.sessions
        WHERE user_id='{UUID(actor)}' ORDER BY expires_at DESC LIMIT 1 RETURNING 1""").startswith("1")
    env={"PATH":os.environ["PATH"],"KUBECONFIG":os.devnull,"HOME":home}
    server=f"http://127.0.0.1:{port}"
    with subprocess.Popen(["goverun","login","--server",server],env=env,stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE,text=True) as login:
        try:
            assert "sign in" in login.stderr.readline()
            link=urlsplit(login.stderr.readline().strip())
            params=parse_qs(link.query)
            assert link.path=="/api/v1/auth/oidc/rootcx/authorize" and params["token_delivery"]==["nonce"]
            callback=urlsplit(params["redirect_uri"][0])
            assert callback.hostname=="127.0.0.1"
            conn=http.client.HTTPConnection(callback.hostname,callback.port,timeout=10)
            for path,expected in [("/wrong",400),(callback.path,200)]:
                conn.request("GET",path+"?auth_nonce="+nonce)
                resp=conn.getresponse()
                assert resp.status==expected
                resp.read()
            conn.close()
            out,diagnostics=login.communicate(timeout=20)
            file=Path(out.strip())
            assert login.returncode==0 and file.resolve().is_relative_to(Path(home).resolve()), (login.returncode, diagnostics.splitlines()[-1:])
            assert file.stat().st_mode & 0o777==0o600
        finally:
            if login.poll() is None: login.terminate()
    assert tenant.api_response("/api/v1/auth/nonce-exchange",{"nonce":nonce})[0]==401


def main(config, cluster, package):
    if not re.fullmatch("rootcx-poc-[a-f0-9]{12}",cluster):
        raise ValueError("use a disposable qualification cluster")
    flags = ["--kubeconfig",config,"--context","kind-"+cluster,"--namespace","goverun-q"]
    client = ["kubectl",*flags]
    server = subprocess.check_output(client+["config","view","--minify","-o","jsonpath={.clusters[0].cluster.server}"],text=True)
    assert re.fullmatch(r"https://127[.]0[.]0[.]1:\d+",server)
    tenant = Tenant(client)
    admin = tenant.operator_token()
    run = uuid4().hex[:8]
    role = "delivery-"+run
    tenant.api("/api/v1/roles",{"name":role,"permissions":["admin:workloads.deploy:portal","app:portal:invoke"]},admin)
    alice = tenant.invite("owner-"+run,admin)
    other = tenant.invite("peer-"+run,admin)
    token = alice["accessToken"]
    tenant.api("/api/v1/roles/assign",{"userId":alice["user"]["id"],"role":role},admin)
    image = json.loads((Path(package)/"workload.json").read_text())["image"]
    with tempfile.TemporaryDirectory() as tmp, tempfile.TemporaryDirectory() as home, forward(client,9100) as port:
        private = Path(tmp)/"token"
        private.write_text(admin)
        private.chmod(0o600)
        sign_in(tenant,alice["user"]["id"],home,port)
        def employee(*args, user=None, app="portal", error=None):
            # The employee process has no cluster configuration, operator token or PKI files.
            env={"PATH":os.environ["PATH"],"KUBECONFIG":os.devnull,"HOME":home}
            if user: env["GOVERUN_TOKEN"]=user
            r=subprocess.run(["goverun",*args,"--server",f"http://127.0.0.1:{port}","--app",app],
                             text=True,capture_output=True,env=env)
            if error:
                assert r.returncode and f"HTTP {error}" in r.stderr, r.stderr
                return
            if r.returncode and not r.stdout.endswith("denied\n"):
                raise RuntimeError(r.stderr)
            return r.stdout.strip().split()
        def sync():
            subprocess.run(["goverun","operator",*flags,"sync",package,"--token-file",str(private)],check=True)
        args=["deploy","--image",image]
        employee(*args,user=other["accessToken"],error=403)
        employee(*args,app="tasks",error=403)
        wrong,_=employee("deploy","--image","sha256:"+"0"*64)
        sync()
        assert employee("status",wrong)[1]=="denied"
        revoked,_=employee(*args)
        tenant.api("/api/v1/roles/"+role,{"permissions":[]},admin,method="PATCH")
        sync()
        tenant.api("/api/v1/roles/"+role,{"permissions":["admin:workloads.deploy:portal","app:portal:invoke"]},admin,method="PATCH")
        assert employee("status",revoked)[1]=="denied"
        args+=["--request-id",str(uuid4())]
        request,state=employee(*args)
        assert state=="pending" and employee(*args)==[request,state]
        employee("deploy","--image",image,error=409)
        with subprocess.Popen(["goverun","operator",*flags,"sync",package,"--watch","--token-file",str(private)],
                              start_new_session=True) as watcher:
            try:
                status=employee("status",request,"--wait")
                assert status[-1]=="deployed",status
            finally:
                if watcher.poll() is None:
                    os.killpg(watcher.pid,signal.SIGTERM)
        assert employee("status",request)[1]=="deployed"
        assert employee(*args)==[request,"deployed"]
        assert tenant.sql(f"""SELECT count(*) FROM rootcx_system.oci_deployments d JOIN pooled.http_audit a ON a.trace=d.id
            WHERE d.id='{UUID(request)}' AND d.actor=a.actor AND a.status=202""")=="1"
        assert tenant.sql("SELECT count(*) FROM pg_roles WHERE rolname='pool_portal' AND rolcanlogin")=="0"
        url = urlsplit(tenant.api("/api/v1/apps/portal/web-session",{},token)["url"])
        with forward(client,9101) as web:
            conn=http.client.HTTPConnection("127.0.0.1",web,timeout=10)
            headers={"Host":url.hostname,"Origin":"https://"+url.hostname}
            conn.request("POST",url.path,url.fragment,headers=headers)
            response=conn.getresponse()
            assert response.status==204,response.status
            headers["Cookie"]=response.getheader("set-cookie").split(";")[0]
            response.read()
            conn.request("GET","/",headers=headers)
            response=conn.getresponse()
            assert response.status==200,response.status
            payload=json.loads(response.read())
            assert payload["email"]==alice["user"]["email"] and payload["sql"] is False
            tenant.api("/api/v1/roles/"+role,{"permissions":[]},admin,method="PATCH")
            conn.request("GET","/",headers=headers)
            assert conn.getresponse().status==403
            conn.close()
    print("PASS scoped delivery, digest approval, live revocation, retries, audit, HTTP-only app and access withdrawal")


if __name__=="__main__":
    main(*sys.argv[1:])
