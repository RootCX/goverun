"""Cold backup and recovery of a Goverun tenant. Requires an explicit operator context."""
import argparse
from contextlib import contextmanager
import hashlib
import ipaddress
import json
import os
import re
from pathlib import Path
import subprocess
import sys
import tempfile
import time

ARCHIVE = """import os,sys,tarfile
with tarfile.open(fileobj=sys.stdout.buffer,mode=\'w|gz\') as out:
    for name in sorted(os.listdir(\'/volume\')):
        if name != \'lost+found\': out.add(\'/volume/\'+name,arcname=name)
"""
EXTRACT = """import sys,tarfile
with tarfile.open(fileobj=sys.stdin.buffer,mode=\'r|gz\') as src:
    src.extractall(\'/volume\',filter=\'data\')
"""

VOLUMES=("postgres","core")
SECRETS=("database","core-keys","rootcx-pool-users")


def file_digest(path):
    h=hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda:f.read(1024*1024),b""): h.update(chunk)
    return h.hexdigest()


METRIC_HELP = {
    "ready_replicas": "Ready replicas by tenant and component.",
    "desired_replicas": "Configured replicas by tenant and component.",
    "sql_clients": "PostgreSQL client connections on the primary.",
    "sql_max_connections": "Configured PostgreSQL connection limit.",
    "sql_probe_success": "Whether the primary returned metrics.",
    "sql_synchronous_replicas": "Streaming replicas eligible for synchronous acknowledgements.",
    "unfinished_requests_1h": "Unfinished requests started between two minutes and one hour ago.",
    "observed_timestamp_seconds": "Unix time of the last tenant observation.",
}


class Operations:
    def __init__(self,args):
        self.a=args
        self.k=["kubectl","--kubeconfig",str(args.kubeconfig),"--context",args.context,"-n",args.namespace]
        self.h=["helm","--kubeconfig",str(args.kubeconfig),"--kube-context",args.context,"-n",args.namespace]
        self.release=json.loads(self.kube("get","service","core","-o","json"))["metadata"]["annotations"]["meta.helm.sh/release-name"]
        self.values=json.loads(subprocess.check_output(self.h+["get","values",self.release,"--all","-o","json"]))

    def kube(self,*args,body=None):
        return subprocess.check_output(self.k+list(args),input=body,text=True).strip()

    def restore_workload(self, release, config, gateway):
        # The target cluster owns routing and isolation, even for an older archive.
        isolation=self.values.get("isolation", {})
        profile=isolation.get("profile","standard")
        runtime=isolation.get("runtimeClassName") if profile=="hardened" else ""
        if profile not in ("hardened","standard") or (not runtime and (profile=="hardened" or config.get("runtimeClassName"))):
            raise ValueError("restore sandboxed workloads into a hardened tenant with an application runtime")
        builds=self.values.get("builds") or {}
        config.update(gatewayIP=gateway, webIngress=self.values.get("webIngress") or {},
                      podIdentity=self.values.get("podIdentity", "fixed"),runtimeClassName=runtime,
                      pullSecret=builds.get("pullSecret","") if builds.get("enabled") else "")
        # Reserve stdout for the machine-readable recovery receipt.
        subprocess.run(self.h+["install",release,str(self.a.workload_chart),"-f","-","--wait","--timeout","4m"],
                       input=json.dumps(config),text=True,check=True,stdout=sys.stderr)

    def scale(self,component,n):
        self.kube("scale","deploy/"+component,"--replicas="+str(n))
        if n: self.kube("rollout","status","deploy/"+component,"--timeout=4m")
        else: self.kube("wait","--for=delete","pod","-l","component="+component,"--timeout=3m")

    @contextmanager
    def lock(self):
        uid=self.kube("create","configmap","rootcx-onprem-operation","--from-literal=operation="+self.a.action,"-o","jsonpath={.metadata.uid}")
        try: yield
        finally:
            if self.kube("get","configmap","rootcx-onprem-operation","-o","jsonpath={.metadata.uid}")==uid:
                self.kube("delete","configmap","rootcx-onprem-operation")

    @contextmanager
    def volume(self,component,writing=False):
        name="rootcx-recovery-"+component
        # Follow the volume owner's pod identity, including cluster-assigned UIDs.
        context=json.loads(self.kube("get","deploy",component,"-o","jsonpath={.spec.template.spec.securityContext}"))
        pod={"apiVersion":"v1","kind":"Pod","metadata":{"name":name},"spec":{
            "automountServiceAccountToken":False,"enableServiceLinks":False,"restartPolicy":"Never",
            "securityContext":context,
            "containers":[{"name":"archive","image":self.values["connectorImage"],"command":["sleep","86400"],
            "securityContext":{"readOnlyRootFilesystem":True,"allowPrivilegeEscalation":False,"capabilities":{"drop":["ALL"]}},
            "volumeMounts":[{"name":"data","mountPath":"/volume","readOnly":not writing}]}],
            "volumes":[{"name":"data","persistentVolumeClaim":{"claimName":component+"-data","readOnly":not writing}}]}}
        self.kube("create","-f","-",body=json.dumps(pod))
        try:
            self.kube("wait","--for=condition=Ready","pod/"+name,"--timeout=3m")
            yield name
        finally: self.kube("delete","pod",name,"--wait=true","--timeout=2m")

    def snapshot(self):
        releases=json.loads(subprocess.check_output(self.h+["list","-o","json"]))
        apps={}
        for rel in releases:
            if rel["chart"].startswith(("rootcx-workload-","goverun-workload-")):
                apps[rel["name"]]=json.loads(subprocess.check_output(self.h+["get","values",rel["name"],"--all","-o","json"]))
        protected={s:json.loads(self.kube("get","secret",s,"-o","json"))["data"] for s in SECRETS}
        return {"format":1,"namespace":self.a.namespace,"apps":apps,"secrets":protected,
                "coreImage":self.values["coreImage"],"postgresImage":self.values["postgresImage"]}

    def primary(self, tool):
        pod=self.kube("get","clusters.postgresql.cnpg.io","pg","-o","jsonpath={.status.currentPrimary}")
        if not re.fullmatch("pg-[1-9][0-9]*",pod):
            raise RuntimeError("no managed primary")
        # OpenShift assigns a numeric UID. libpq would use it as the database role.
        return ["exec","-i",pod,"-c","postgres","--",tool,"-U","postgres","-d","rootcx"]

    def metrics(self):
        labels=json.dumps(self.a.namespace)
        managed=self.values.get("cloudNativePG")
        deployments=[json.loads(self.kube("get","deploy","core","-o","json"))]
        deployments.extend(json.loads(self.kube("get","deploy","-l","rootcx.io/workload","-o","json"))["items"])
        if not managed:
            deployments.append(json.loads(self.kube("get","deploy","postgres","-o","json")))
        rows=[]
        def replicas(name, ready, desired):
            target = f'tenant={labels},component={json.dumps(name)}'
            rows.extend([f'rootcx_tenant_ready_replicas{{{target}}} {ready}',
                         f'rootcx_tenant_desired_replicas{{{target}}} {desired}'])
        for item in deployments:
            replicas(item["metadata"]["name"],item.get("status",{}).get("readyReplicas",0),item["spec"]["replicas"])
        if managed:
            import managed_recovery
            db=json.loads(self.kube("get","clusters.postgresql.cnpg.io","pg","-o","json"))
            replicas("postgres",db.get("status",{}).get("readyInstances",0),db["spec"]["instances"])
            for key, value in managed_recovery.metrics(self).items():
                rows.append(f'rootcx_tenant_{key}{{tenant={labels}}} {value}')
        rows.append(f'rootcx_tenant_observed_timestamp_seconds{{tenant={labels}}} {int(time.time())}')
        out=self.a.textfile
        with tempfile.NamedTemporaryFile(mode="w",dir=out.parent,delete=False) as f:
            for key, help_text in METRIC_HELP.items():
                name = "rootcx_tenant_" + key
                samples = [row for row in rows if row.startswith(name + "{")]
                if samples:
                    f.write(f"# HELP {name} {help_text}\n# TYPE {name} gauge\n")
                    f.write("\n".join(samples)+"\n")
            f.flush(); os.fsync(f.fileno())
        os.chmod(f.name,0o644); os.replace(f.name,out)
        return {"samples":len(rows)}

    def audit(self):
        output=self.a.output
        if output.exists(): raise FileExistsError(output)
        with tempfile.NamedTemporaryFile(dir=output.parent,delete=False) as f:
            path=Path(f.name)
        try:
            query = """SELECT to_jsonb(a) FROM rootcx_system.audit_log a
                UNION ALL SELECT to_jsonb(h) FROM pooled.http_audit h
                UNION ALL SELECT jsonb_build_object('evidence',to_jsonb(e)) FROM rootcx_system.governance_evidence e
                UNION ALL SELECT jsonb_build_object('deployment',to_jsonb(d)-'contract') FROM rootcx_system.oci_deployments d
                UNION ALL SELECT jsonb_build_object('revision',to_jsonb(r)) FROM rootcx_system.orm_revisions r"""
            cmd=self.k+["exec","deploy/postgres","--","sh","-ec",
                'PGPASSWORD="$POSTGRES_PASSWORD" exec psql -XqAt -v ON_ERROR_STOP=1 -h /tmp -U rootcx -d rootcx -c "$1"', "audit", query]
            if self.values.get("cloudNativePG"):
                cmd=self.k+self.primary("psql")+["-XqAt","-v","ON_ERROR_STOP=1","-c",query]
            with subprocess.Popen(cmd,stdin=subprocess.DEVNULL,stdout=subprocess.PIPE) as rows:
                try: subprocess.run(self.encrypt(path),stdin=rows.stdout,check=True)
                finally: rows.stdout.close()
                if rows.wait()!=0: raise RuntimeError("audit export incomplete")
            os.link(path,output)
            return {"sha256":file_digest(output),"encrypted_bytes":output.stat().st_size}
        finally: path.unlink(missing_ok=True)

    def backup(self):
        if self.values.get("cloudNativePG"):
            import managed_recovery
            return managed_recovery.backup(self)
        dst=self.a.directory
        dst.mkdir(mode=0o700,parents=False,exist_ok=False)
        with self.lock():
            for component in VOLUMES:
                if self.kube("get","deploy",component,"-o","jsonpath={.status.readyReplicas}")!="1":
                    raise RuntimeError("backup requires a ready single-replica tenant")
            metadata=self.snapshot()
            stopped=[]
            t0=time.monotonic()
            try:
                stopped.append("core"); self.scale("core",0)
                if (self.values.get("builds") or {}).get("enabled"):
                    # Stop admission before checking the physical snapshot for queued code.
                    queued = self.kube("exec","deploy/postgres","--","sh","-ec",
                        'PGPASSWORD="$POSTGRES_PASSWORD" exec psql -XqAt -v ON_ERROR_STOP=1 -h /tmp -U rootcx -d rootcx '
                        '-c "SELECT count(*) FROM rootcx_system.build_inputs"')
                    if queued.strip() != "0":
                        raise RuntimeError("wait for build inputs to drain before cold backup")
                stopped.append("postgres"); self.scale("postgres",0)
                metadata["checkpoint_unix"]=time.time()
                metadata["sha256"]={}
                for component in VOLUMES:
                    with self.volume(component) as pod, subprocess.Popen(self.k+["exec",pod,"--","python3","-c",ARCHIVE],stdout=subprocess.PIPE) as archive:
                        path=dst/(component+".cms")
                        try:
                            subprocess.run(self.encrypt(path),stdin=archive.stdout,check=True)
                        finally: archive.stdout.close()
                        if archive.wait()!=0: raise RuntimeError("volume archive failed")
                        metadata["sha256"][component]=file_digest(path)
                subprocess.run(self.encrypt(dst/"manifest.cms"),input=json.dumps(metadata).encode(),check=True)
            finally:
                for component in reversed(stopped): self.scale(component,1)
        return {"seconds_with_write_pause":round(time.monotonic()-t0,2),"checkpoint_unix":metadata["checkpoint_unix"],
                "encrypted_archive_bytes":sum(f.stat().st_size for f in dst.iterdir())}

    def encrypt(self,path):
        return ["openssl","cms","-encrypt","-binary","-stream","-outform","DER","-aes-256-gcm","-out",str(path),str(self.a.certificate)]

    def decrypt(self,path):
        return ["openssl","cms","-decrypt","-binary","-inform","DER","-in",str(path),"-recip",str(self.a.certificate),"-inkey",str(self.a.key)]

    def restore(self):
        import managed_recovery
        if self.values.get("cloudNativePG"):
            return managed_recovery.restore(self)
        a=self.a; t0=time.monotonic()
        meta=json.loads(subprocess.check_output(self.decrypt(a.directory/"manifest.cms")))
        if meta["format"]!=1 or any(meta[k]!=self.values[k] for k in ("postgresImage","coreImage")):
            raise RuntimeError("restore requires the archived Core and PostgreSQL versions")
        # Authenticate all CMS envelopes before writing a byte to either target PVC.
        with self.lock(),tempfile.TemporaryDirectory() as clear:
            if self.kube("get","deploy","-l","rootcx.io/workload","-o","name"):
                raise RuntimeError("restore requires a fresh tenant with no workloads")
            for component in VOLUMES:
                if self.kube("get","deploy",component,"-o","jsonpath={.spec.replicas}")!="0":
                    raise RuntimeError("install the target tenant with maintenance=true first")
                source=a.directory/(component+".cms")
                if file_digest(source)!=meta["sha256"][component]: raise ValueError("archive digest mismatch")
                with (Path(clear)/component).open("wb") as target:
                    subprocess.run(self.decrypt(source),stdout=target,check=True)
                with self.volume(component,True) as pod:
                    existing=self.kube("exec",pod,"--","find","/volume","-mindepth","1","-maxdepth","1","!","-name","lost+found")
                    if existing: raise RuntimeError("refusing to overwrite a populated "+component+" volume")
            for app in meta["apps"]:
                self.kube("get","secret",app+"-tls","-o","name")
                if meta["apps"][app].get("directApi"):
                    if not self.values.get("directApi"):
                        raise RuntimeError("enable directApi before restoring delegated workloads")
                    self.kube("get","secret",app+"-direct","-o","name")
            for component in VOLUMES:
                with self.volume(component,True) as pod,(Path(clear)/component).open("rb") as source:
                    subprocess.run(self.k+["exec","-i",pod,"--","python3","-c",EXTRACT],stdin=source,check=True)
            for name in SECRETS:
                self.kube("patch","secret",name,"--type=merge","--patch-file=/dev/stdin",body=json.dumps({"data":meta["secrets"][name]}))
            self.scale("postgres",1)
            gateway=str(ipaddress.ip_address(self.kube("get","svc","core","-o","jsonpath={.spec.clusterIP}")))
            sql=["BEGIN;", managed_recovery.RESET_ENROLLMENT, managed_recovery.RESET_BUILDS, """DO $$ BEGIN
                   IF to_regclass('rootcx_system.oci_deployments') IS NOT NULL THEN
                       UPDATE rootcx_system.oci_deployments SET state='expired',finished_at=now() WHERE state IN ('pending','applying');
                   END IF;
                   IF to_regclass('rootcx_system.oidc_state') IS NOT NULL THEN
                       TRUNCATE rootcx_system.oidc_state;
                   END IF;
                   IF to_regclass('pooled.version') IS NOT NULL THEN
                   TRUNCATE pooled.requests, pooled.context;
                   IF to_regclass('pooled.web_sessions') IS NOT NULL THEN TRUNCATE pooled.web_sessions CASCADE; END IF;
                   IF to_regclass('pooled.direct_leases') IS NOT NULL THEN TRUNCATE pooled.direct_leases; END IF;
                   DELETE FROM rootcx_system.sessions;
                   DELETE FROM rootcx_system.auth_nonces;
                   DELETE FROM rootcx_system.magic_link_tokens;
                   UPDATE pooled.commands SET deadline=now() WHERE xid IS NULL;
                   UPDATE pooled.http_audit SET status=499,finished_at=clock_timestamp() WHERE finished_at IS NULL;
               END IF; END $$;"""]
            for release,config in meta["apps"].items():
                self.restore_workload(release, config, gateway)
                address=str(ipaddress.ip_address(self.kube("get","svc",release,"-o","jsonpath={.spec.clusterIP}")))
                app=config["appId"]
                import re
                if not re.fullmatch(r"[a-z][a-z0-9_]{0,40}",app): raise ValueError("invalid archived app id")
                for table in ("workloads","routes"):
                    sql.append(f"UPDATE pooled.{table} SET address='{address}' FROM rootcx_system.app_installations i WHERE installation=i.id AND i.active AND i.app_id='{app}';")
            self.kube("exec","-i","deploy/postgres","--","sh","-ec",'PGPASSWORD="$POSTGRES_PASSWORD" exec psql -Xq -v ON_ERROR_STOP=1 -h /tmp -U rootcx -d rootcx',body="\n".join(sql+["COMMIT;"]))
            subprocess.run(self.h+["upgrade",self.release,str(a.tenant_chart),"--reuse-values","--set","maintenance=false","--wait","--timeout","4m"],check=True,stdout=sys.stderr)
        return {"seconds_to_ready":round(time.monotonic()-t0,2),"checkpoint_unix":meta["checkpoint_unix"],"workloads":len(meta["apps"])}


def main():
    os.umask(0o077)
    parser=argparse.ArgumentParser(prog="goverun operator recover",description=__doc__)
    for name in ("kubeconfig","context","namespace"): parser.add_argument("--"+name,required=True)
    s=parser.add_subparsers(dest="action",required=True)
    for name in ("backup","restore"):
        p=s.add_parser(name);p.add_argument("directory",type=Path);p.add_argument("--certificate",type=Path,required=True)
        if name=="restore":
            p.add_argument("--manifest-sha256",help="Required for CloudNativePG, from the trusted backup receipt")
            for arg in ("key","workload-chart","tenant-chart"):p.add_argument("--"+arg,type=Path,required=True)
    met=s.add_parser("metrics");met.add_argument("--textfile",required=True,type=Path)
    audit=s.add_parser("audit");audit.add_argument("--certificate",required=True,type=Path);audit.add_argument("--output",required=True,type=Path)
    args=parser.parse_args()
    ops=Operations(args)
    print(json.dumps(getattr(ops,args.action)()))


if __name__=="__main__": main()
