"""Independently reconcile the employee responses with PostgreSQL and actual Kubernetes pods."""
import argparse
import hashlib
from concurrent.futures import ThreadPoolExecutor
import json
import subprocess
from datetime import datetime, timezone
from pathlib import Path
from uuid import UUID
from tenant import Tenant
from verify import local_target, TENANTS

HERE = Path(__file__).parent
APPS = json.loads((HERE / "chart/files/apps.json").read_text())


def verify(state, released=False, *, benchmark_id=None, pool_size=1, paired=False):
    if paired and (not released or not benchmark_id):
        raise ValueError("paired load needs the benchmark cohort and installed charts")
    if benchmark_id is not None and not released:
        raise ValueError("the pool benchmark requires the installed charts")
    base = local_target(str(state/"kubeconfig"),"kind-"+(state/"name").read_text().strip())
    tenants = {ns:Tenant(base+["-n",ns]) for ns in TENANTS}
    admins = {ns:t.operator_token() for ns,t in tenants.items()}
    foreign = {ns:t.invite("peer-"+ns,admins[ns])["accessToken"] for ns,t in tenants.items()}

    def pods(t):
        selector = "component=application"
        if released:
            selector += ",execution in (" + ",".join(a["id"]+"-pool" for a in APPS) + ")"
        items = json.loads(subprocess.check_output(t.kubectl+["get","pods","-l",selector,"-o","json"]))["items"]
        assert len(items) == 3
        assert all(p["status"]["phase"] == "Running" and all(c["ready"] and c["restartCount"]==0 for c in p["status"]["containerStatuses"]) for p in items)
        return {p["metadata"]["labels"]["execution"]:p["metadata"]["uid"] for p in items}

    def address(t, name):
        return subprocess.check_output(t.kubectl+["get","service",name,"-o","jsonpath={.spec.clusterIP}"],text=True)

    def verify_network(t, peer):
        # Both tenants' database Services are ready before the check. The Core SQL
        # listener is a positive control on the same connection path as each ORM.
        probe = """
import json,socket,sys
good, blocked = json.loads(sys.argv[1])
with socket.create_connection(good,timeout=3): pass
for endpoint in blocked:
    try:
        with socket.create_connection(endpoint,timeout=1.5): pass
    except (TimeoutError,ConnectionRefusedError): continue
    raise AssertionError('unexpected network access to protected service')
"""
        routes = [(address(t,"postgres"),5432),(address(peer,"postgres"),5432),(address(peer,"core"),6432)]
        if released:
            routes.extend([(address(t,"core"),9100),(address(peer,"core"),9443)])
        gateway = (address(t,"core"),6432)
        def probe_app(app):
            subprocess.run(t.kubectl+["exec",("deploy/rx-"+app["id"] if released else "deploy/"+app["deployment"]+"-pool"),"-c","connector","--",
                                      "python3","-c",probe,json.dumps([gateway,routes])],check=True)
        with ThreadPoolExecutor(max_workers=len(APPS)) as probes:
            list(probes.map(probe_app, APPS))
        return len(APPS)*len(routes)

    def check(i,n):
        ns, peer = TENANTS[i], TENANTS[1-i]
        t = tenants[ns]
        before = pods(t)
        assert set(before) == {a["id"]+"-pool" for a in APPS}
        network = verify_network(t,tenants[peer])
        previous, refs, existing = [], {}, {}
        # Leave tenant B as a small control unless qualifying both tenants under load.
        expected_size = pool_size if paired or i == 0 else 1
        denials = "SELECT count(*) FROM pooled.http_audit WHERE route='/api/v1/native/pooled/{app}/{*path}' AND status=403 AND actor IS NOT NULL"
        before_denied = int(t.sql(denials)) if released else 0
        cutoff = int(t.sql("SELECT coalesce(max(id),0) FROM rootcx_system.audit_log"))
        for item in APPS:
            name, table = item["id"], item["collection"]
            snapshot=json.loads(t.sql(f"SELECT coalesce(json_agg(json_build_array('{name}',owner_id,id,{item['reference']},{item['field']})),'[]') FROM {name}.{table}"))
            refs[name] = []
            for row in snapshot:
                _, owner, key, ref, value = row
                if benchmark_id and ref.startswith(f"{ns}/{name}/{benchmark_id}/"):
                    existing[ref] = [owner,key,value]
                else:
                    previous.append(row)
                    refs[name].append(ref)
        options = ["release", refs] if released else []
        if benchmark_id:
            assert len(existing) in (0, n*len(APPS)), "incomplete benchmark cohort"
            options.append({"cohort":benchmark_id, "size":expected_size, "rows":existing})
        output = subprocess.check_output(t.kubectl+["exec","-i","deploy/core","-c","sql-gateway","--","python3","-B","-c",
                 (HERE/"pooled/driver.py").read_text()], input=json.dumps([admins[ns],ns,n,foreign[peer]]+options),text=True,timeout=480)
        result = json.loads(output)
        final = sorted(result.pop("final"))
        committed = sorted(result.pop("committed"))
        if benchmark_id:
            result["cohort_sha256"] = hashlib.sha256(json.dumps([row[:4] for row in final]).encode()).hexdigest()
        actual, audit = [], []
        physical_logins = {}
        for app in APPS:
            name, table = app["id"], app["collection"]
            pids = [int(c["pid"]) for c in result["apps"][name]["connections"]]
            assert len(set(pids)) == expected_size
            ids = ",".join(map(str,pids))
            verified = int(t.sql(f"SELECT count(*) FROM pg_stat_activity WHERE pid IN ({ids}) AND datname='rootcx' AND usename='pool_{name}'"))
            assert verified == expected_size, (name, verified, expected_size)
            physical_logins[name] = "pool_" + name
            for other in APPS:
                if other["id"] == name:
                    continue
                relation = other["id"] + "." + other["collection"]
                assert t.sql(f"SELECT has_any_column_privilege('pool_{name}', '{relation}', 'SELECT,UPDATE')") == "f"
            flags = t.sql(f"SELECT relrowsecurity AND relforcerowsecurity AND NOT rolsuper AND NOT rolbypassrls AND relowner <> r.oid FROM pg_class c, pg_roles r WHERE c.oid='{name}.{table}'::regclass AND r.rolname='pool_{name}'")
            assert flags == "t"
            actual += json.loads(t.sql(f"SELECT json_agg(json_build_array('{name}',owner_id,id,{app['reference']},{app['field']})) FROM {name}.{table}"))
            audit += json.loads(t.sql(f"SELECT coalesce(json_agg(json_build_array('{name}',actor_uid,record_id,trigger_ref,new_record->>'{app['field']}')), '[]') FROM rootcx_system.audit_log WHERE id>{cutoff} AND operation='UPDATE' AND table_schema='{name}' AND table_name='{table}'"))
        assert actual and sorted(actual) == sorted(final+previous), "canonical data differs from independent employee oracle"
        assert sorted(audit) == committed, "canonical audit differs from committed employee writes"
        if released:
            calls = sorted(result.pop("direct_calls"))
            # Join both audit levels by trace, compare the exact app, actor and decision.
            traced = json.loads(t.sql("""SELECT coalesce(json_agg(json_build_array(c.parent_trace,c.source_app,c.actor,c.status)), '[]')
                FROM pooled.http_audit c JOIN pooled.http_audit p ON c.parent_trace=p.trace AND c.actor=p.actor
                WHERE p.status=200 AND c.target='describe_app' AND c.route='/v1/tools/{target}'
                  AND c.installation IS NOT NULL AND c.finished_at IS NOT NULL
                  AND c.parent_trace IN (""" + ",".join("'"+str(UUID(row[0]))+"'" for row in calls) + ")"))
            assert sorted(traced) == calls, "delegated audit differs from the employee oracle"
            result["direct"]["matched_audit_pairs"] = len(traced)
            joined = int(t.sql(f"""SELECT count(*) FROM rootcx_system.audit_log a JOIN pooled.http_audit h
                ON a.trigger_ref=h.trace::text AND a.actor_uid=h.actor AND h.status=200
                WHERE a.id>{cutoff} AND a.operation='UPDATE' AND a.table_schema IN ('expenses','procurement','support')"""))
            assert joined == len(committed)
            denied=int(t.sql(denials)) - before_denied
            assert denied >= 6
            result.update(http_trace_links=joined,authenticated_denials_logged=denied)
        assert pods(t) == before
        return {**result,"postgresql":t.sql("SHOW server_version"),"network_paths_denied":network,
                "postgres_verified_pool_logins":physical_logins,
                "connections_per_app":expected_size,"containers_per_app_pod":2,
                "checks":["Exact visible row sets","Owner-only updates","Foreign updates denied","Rollback",
                          "SQL error followed by reuse","Unbound reads and writes denied",
                          "Role withdrawn and restored on the same bearer","Foreign tenant JWT denied"],
                "stable_application_pods":len(before),"rows_reconciled":len(final),"audit_updates_reconciled":len(audit)}
    if paired:
        with ThreadPoolExecutor(max_workers=2) as workers:
            checks=[workers.submit(check,i,200) for i in range(2)]
            results={ns:f.result() for ns,f in zip(TENANTS,checks)}
    else:
        results = {TENANTS[1]:check(1,8),TENANTS[0]:check(0,200)}
    return {"finished_utc":datetime.now(timezone.utc).isoformat(),**runtime_versions(base,tenants[TENANTS[0]],released),"tenants":results}


def runtime_versions(base, tenant, released=False):
    def runtime(deploy, *cmd):
        if released:
            deploy = "rx-"+{"notes-pool":"expenses","procurement-pool":"procurement","support-pool":"support"}[deploy]
        return subprocess.check_output(tenant.kubectl+["exec","deploy/"+deploy,"-c","app","--",*cmd],text=True).strip()
    versions = {"SQLAlchemy":runtime("notes-pool","python3","-c","import sqlalchemy;print(sqlalchemy.__version__)"),
                "Prisma":runtime("procurement-pool","node","-p","require('@prisma/client/package.json').version"),
                "Hibernate":runtime("support-pool","sh","-c",'basename /app/lib/hibernate-core-*.jar')}
    kube_version = json.loads(subprocess.check_output(base+["version","-o","json"]))["serverVersion"]["gitVersion"]
    return {"kubernetes":kube_version,"orms":versions}


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--state",required=True,type=Path)
    p.add_argument("--output",type=Path)
    args = p.parse_args()
    report = json.dumps(verify(args.state),indent=2)+"\n"
    if args.output:
        args.output.write_text(report)
    print(report)
