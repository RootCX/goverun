"""Exercise the published CLI with synthetic identities on a disposable kind tenant."""
from contextlib import contextmanager
import http.client
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit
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
        def employee(*args, user=token, app="portal", error=None):
            # The employee process has no cluster configuration, operator token or PKI files.
            env={"PATH":os.environ["PATH"],"GOVERUN_TOKEN":user,"KUBECONFIG":os.devnull,"HOME":home}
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
        sync()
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
