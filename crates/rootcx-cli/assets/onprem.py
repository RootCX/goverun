"""Operator-side lifecycle of one shared OCI application in an explicit tenant."""
import argparse
import base64
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import time
from uuid import UUID

ID = re.compile(r"[a-z][a-z0-9_]{0,40}")
COLUMN = re.compile(r"[a-z][a-z0-9_]{0,62}")
ORM_COLUMN = re.compile(r"[A-Za-z][A-Za-z0-9_]{0,62}")
METHOD = re.compile(r"(?:[a-zA-Z][a-zA-Z0-9_]{0,62}|@job)")


def checked(name, pattern):
    if not isinstance(name, str) or not pattern.fullmatch(name):
        raise ValueError(f"invalid identifier {name!r}")
    return name


def package(path):
    source = path/"manifest.json"
    app_id = path.name.replace("-", "_")
    manifest = json.loads(source.read_text()) if source.exists() else {
        "appId": app_id, "name": app_id, "version": "1.0.0", "dataContract": []
    }
    work = json.loads((path/"workload.json").read_text())
    app = checked(manifest["appId"], ID)
    if app in {"core","postgres","rootcx","pooled","public","information_schema","rootcx_system","rootcx_ext","cron","pgmq"} or app.startswith("pg_"):
        raise ValueError("reserved application")
    grants = projections(manifest, work.get("collections", []))
    if work.keys()-{"image","collections","callbacks","command","arguments"}: raise ValueError("unknown workload field")
    callbacks = {}
    for item in work.get("callbacks",[]):
        method=checked(item["method"],METHOD)
        entity,field=item["entity"],item["field"]
        if method in callbacks or entity not in grants or field not in grants[entity][1]:
            raise ValueError("invalid callback projection")
        callbacks[method]=(entity,field)
    return app,manifest,work,grants,callbacks


def projection_owner(item, fields):
    scope = item.get("scope", "user")
    owners = [f for f in fields.values() if f.get("owner")]
    if scope == "user":
        if len(owners) != 1:
            raise ValueError("one user owner is required")
        owner = owners[0]
        if owner["type"] not in ("uuid","text") and not (owner["type"]=="entity_link" and owner.get("references")=={"entity":"core:users","field":"id"}):
            raise ValueError("ownership must identify a user")
        if "scope" not in item:
            return owner["name"]
        if item.get("owner") != owner["name"]:
            raise ValueError("incorrect user owner")
    elif owners:
        raise ValueError("conflicting ownership rules")
    elif scope == "shared":
        if "owner" in item: raise ValueError("shared tables cannot have an owner")
        return None
    elif scope not in ("mapped", "parent"):
        raise ValueError("invalid scope")
    owner = checked(item.get("owner"), ORM_COLUMN)
    if not fields.get(owner,{}).get("required") or owner not in item["select"]:
        raise ValueError("a readable non-null owner is required")
    if scope == "mapped" and fields[owner]["type"] != "number":
        raise ValueError("a numeric mapped owner is required")
    if scope == "parent" and owner == "id":
        raise ValueError("expected a parent key")
    return owner


def projections(manifest, collections, *, reviewed=False):
    tables = {t["entityName"]:t for t in manifest["dataContract"]}
    grants = {}
    for item in collections:
        # A workload.json must never be able to assert a reviewed ORM scope.
        scoped = reviewed and "scope" in item
        allowed_keys = {"entity","select","update","insert","delete"}
        if scoped: allowed_keys.update(("scope","owner","protectedRead"))
        # Core alone provisions profiles. The recipe never expands SQL grants.
        if (scoped and item["scope"]=="mapped" and item.get("owner")=="id"
                and not item.get("protectedRead") and isinstance(item.get("provision"),dict)):
            allowed_keys.add("provision")
        if item.keys()-allowed_keys: raise ValueError("unknown projection field")
        entity = checked(item["entity"], COLUMN)
        table = tables[entity]
        fields = {f["name"]:f for f in table["fields"]}
        if entity in grants or table.get("derivedFrom") or table.get("share"):
            raise ValueError("a canonical table is required")
        selected, updated = item["select"], item.get("update",[])
        inserted, deleted = item.get("insert",[]), item.get("delete",False)
        if not isinstance(inserted,list) or not isinstance(deleted,bool): raise ValueError("invalid insert/delete projection")
        if not isinstance(selected,list) or not isinstance(updated,list) or not selected:
            raise ValueError("invalid projection")
        for names in (selected,updated,inserted):
            for name in names: checked(name, ORM_COLUMN if scoped else COLUMN)
            if len(set(names)) != len(names): raise ValueError("duplicate column")
        owner = projection_owner(item, fields)
        protected = item.get("protectedRead",False)
        if not isinstance(protected,bool):
            raise ValueError("invalid protectedRead")
        if (protected or owner in (None, "id")) and (updated or inserted or deleted):
            raise ValueError("protected, shared and mapped identity projections are read-only")
        if reviewed and inserted and (owner not in inserted or set(inserted)-set(selected)):
            raise ValueError("insert requires readable columns and owner")
        allowed = {n for n,f in fields.items() if not f.get("sensitive")}
        # Only Core-reviewed v2 ORM projections may grant business timestamps.
        # Server timestamps are absent from this contract and stay read-only.
        clocks = {"created_at", "updated_at"}
        writable_clocks = {name for name in clocks if scoped and name in allowed
                           and fields[name]["type"] == "timestamp"
                           and fields[name].get("default_value") is None}
        writable = allowed - (clocks - writable_clocks) - {"id"}
        if set(selected) - (allowed | {"id"}) or set(updated) - ((set(selected) & writable) - {owner, "created_at"}):
            raise ValueError("invalid column grant")
        required_clocks = {name for name in writable_clocks if fields[name].get("required")}
        if set(inserted) - writable or (inserted and required_clocks - set(inserted)):
            raise ValueError("invalid insert column")
        grants[entity]=([] if protected else selected,updated,inserted,deleted)
    if not grants and tables:
        raise ValueError("a data contract requires at least one approved projection")
    if reviewed and (not grants or grants.keys() != tables.keys()):
        raise ValueError("each reviewed table requires an approved projection")
    return grants


class Tenant:
    def __init__(self,args):
        self.k = ["kubectl","--kubeconfig",str(args.kubeconfig),"--context",args.context,"-n",args.namespace]
        self.h = ["helm","--kubeconfig",str(args.kubeconfig),"--kube-context",args.context,"-n",args.namespace]
        # Inventory must not relay diagnostics containing SQL or cluster credentials.
        self.read_options = {"stderr": subprocess.DEVNULL, "timeout": 30} if getattr(args,"action",None) == "inventory" else {}

    def read(self,*args,body=None):
        return subprocess.check_output(self.k+list(args),input=body,text=True,**self.read_options).strip()

    def sql(self,sql):
        selector=json.loads(self.read("get","svc","postgres","-o","json"))["spec"]["selector"]
        if selector.get("cnpg.io/cluster")=="pg":
            primary=self.read("get","clusters.postgresql.cnpg.io","pg","-o","jsonpath={.status.currentPrimary}")
            if not re.fullmatch(r"pg-[1-9][0-9]*",primary):
                raise RuntimeError("waiting for the database primary")
            return self.read("exec","-i",primary,"-c","postgres","--","psql","-XqAt","-v","ON_ERROR_STOP=1",
                             "-U","postgres","-d","rootcx",body="SET ROLE rootcx;\n"+sql)
        return self.read("exec","-i","deploy/postgres","--","sh","-ec",
            'export PGPASSWORD="$POSTGRES_PASSWORD"; exec psql -XqAt -v ON_ERROR_STOP=1 -h /tmp -U rootcx -d rootcx',body=sql)

    def delivery(self, app, request_id, image, token, action, **extra):
        result=self.read("exec","-i","deploy/core","-c","sql-gateway","--","python3","-c",
            """import json,sys,urllib.request
app,rid,data,token,action=json.load(sys.stdin)
url=f'http://127.0.0.1:9100/api/v1/apps/{app}/deployments/{rid}/{action}'
req=urllib.request.Request(url,data=json.dumps(data).encode(),
    headers={'Content-Type':'application/json','Authorization':'Bearer '+token})
with urllib.request.urlopen(req,timeout=60) as r: print(r.read().decode())""",
            body=json.dumps([app,str(request_id),dict(digest=image.rpartition("@")[2],**extra),token,action]))
        return json.loads(result)

    def apply_reviewed(self,app,request_id,image,token):
        accepted=self.delivery(app,request_id,image,token,"apply")
        if UUID(accepted["revision"])!=request_id or accepted["appId"]!=app:
            raise RuntimeError("unexpected revision")
        return projections(accepted,accepted["collections"],reviewed=True)

    def manifest(self,manifest,token):
        # The operator owns the cluster. Send credentials by stdin to loopback,
        # without putting bearer values in command arguments or Kubernetes audit.
        result=self.read("exec","-i","deploy/core","-c","sql-gateway","--","python3","-c",
            """import json,sys,urllib.request
m,t=json.load(sys.stdin)
req=urllib.request.Request('http://127.0.0.1:9100/api/v1/apps',data=json.dumps(m).encode(),headers={'Content-Type':'application/json','Authorization':'Bearer '+t})
with urllib.request.urlopen(req,timeout=60) as r: print(r.status)""",body=json.dumps([manifest,token]))
        if result not in ("200","201"): raise RuntimeError("Core rejected the manifest")

    def credentials(self,login,remove=False):
        password = None if remove else secrets.token_hex(32)
        for attempt in range(8):
            obj=json.loads(self.read("get","secret","rootcx-pool-users","-o","json"))
            users={}
            for line in base64.b64decode(obj["data"]["users"]).decode().splitlines():
                if not line.strip(): continue
                m=re.fullmatch(r'"(pool_[a-z][a-z0-9_]{0,40})" "([0-9a-f]{64})"',line)
                if not m: raise ValueError("invalid gateway registry")
                users[m[1]]=m[2]
            if remove: users.pop(login,None)
            else: users[login]=password
            content="".join(f'"{k}" "{v}"\n' for k,v in sorted(users.items()))
            encoded=base64.b64encode(content.encode()).decode()
            if encoded!=obj["data"]["users"]:
                patch=[{"op":"test","path":"/metadata/resourceVersion","value":obj["metadata"]["resourceVersion"]},
                       {"op":"replace","path":"/data/users","value":encoded}]
                result=subprocess.run(self.k+["patch","secret","rootcx-pool-users","--type=json","--patch-file=/dev/stdin"],
                    input=json.dumps(patch),capture_output=True,text=True)
                if result.returncode:
                    if attempt==7: raise RuntimeError("gateway registry update failed")
                    time.sleep(.2*(attempt+1))
                    continue
            # Concurrent application deploys may add another login meanwhile.
            # Wait for this login's entry, not for a cached global checksum.
            probe="""import hashlib,sys,signal,os
name,expected=sys.argv[1:]
lines=open('/pool-users/users').read().splitlines()
entry=next((x for x in lines if x.startswith('"'+name+'" ')),'')
if hashlib.sha256(entry.encode()).hexdigest()!=expected: sys.exit(7)
os.kill(1,signal.SIGHUP)"""
            entry = '' if remove else f'"{login}" "{users[login]}"'
            digest=hashlib.sha256(entry.encode()).hexdigest()
            for _ in range(70):
                pods=json.loads(self.read("get","pods","-l","component=core","-o","json"))["items"]
                active=[p["metadata"]["name"] for p in pods if not p["metadata"].get("deletionTimestamp")]
                if active and all(subprocess.run(self.k+["exec",pod,"-c","sql-gateway","--","python3","-c",probe,login,digest],
                                                 capture_output=True).returncode==0 for pod in active):
                    return users.get(login)
                time.sleep(2)
            raise RuntimeError("gateway did not reload its Secret")


INVENTORY_SQL = """
BEGIN READ ONLY;
SET LOCAL statement_timeout='10s';
SELECT json_build_object(
  'apps', ARRAY(
    SELECT json_build_object('appId',a.id,'status',a.status,'version',a.version,
      'active',i.id IS NOT NULL,'installation',i.id,'workloadRegistered',w.installation IS NOT NULL,
      'revision',c.revision,'digest',r.digest,'reviewed',r.reviewer IS NOT NULL,'enabled',c.enabled)
    FROM rootcx_system.apps a
    LEFT JOIN rootcx_system.app_installations i ON i.app_id=a.id AND i.active
    LEFT JOIN pooled.workloads w ON w.installation=i.id
    LEFT JOIN rootcx_system.orm_contracts c ON c.app_id=a.id
    LEFT JOIN rootcx_system.orm_revisions r ON r.app_id=a.id AND r.id=c.revision
    ORDER BY a.id),
  'pending', ARRAY(
    SELECT json_build_object('appId',d.app_id,'id',d.id,'state',d.state,'digest',d.digest,
      'reviewed',d.reviewer IS NOT NULL,'expiresAt',d.expires_at)
    FROM rootcx_system.oci_deployments d
    WHERE d.state='applying' OR (d.state='pending' AND d.expires_at>now())
    ORDER BY d.app_id),
  'agents', ARRAY(
    SELECT json_build_object('appId',g.app_id,'name',g.name)
    FROM rootcx_system.agents g ORDER BY g.app_id)
);
COMMIT;"""


def inventory(t, namespace):
    registration = json.loads(t.sql(INVENTORY_SQL))
    result = {"namespace":namespace}
    for section, keys in (
        ("apps","appId status version active installation workloadRegistered revision digest reviewed enabled"),
        ("pending","appId id state digest reviewed expiresAt"),
        ("agents","appId name"),
    ):
        result[section] = [{key:row[key] for key in keys.split()} for row in registration[section]]

    def objects(kind):
        data = json.loads(t.read("get",kind,"-o","json","--request-timeout=15s"))
        return sorted(data["items"],key=lambda obj:obj["metadata"]["name"])

    def controller(metadata, kind):
        return next((r["uid"] for r in metadata.get("ownerReferences",[])
                     if r.get("controller") and r["kind"] == kind), None)

    # Never include arbitrary annotations, labels, environment, commands or
    # error messages. Malformed image references can contain URL credentials.
    def image(ref):
        if ref and re.fullmatch(r"(?:(?:docker-pullable|docker|containerd|cri-o)://)?[\w.:-]+(?:/[\w.:-]+)*(?:@sha256:[a-f0-9]{64})?",ref):
            return ref
        return None

    result["deployments"] = []
    deployments = {}
    for obj in objects("deployments.apps"):
        meta, spec, status = obj["metadata"], obj["spec"], obj.get("status",{})
        deployments[meta["uid"]] = meta["name"]
        template = spec["template"]
        result["deployments"].append({
            "name":meta["name"], "appId":meta.get("labels",{}).get("rootcx.io/workload"),
            "rolloutId":template.get("metadata",{}).get("labels",{}).get("goverun.io/rollout"),
            "desired":spec.get("replicas",1), "ready":status.get("readyReplicas",0),
            "updated":status.get("updatedReplicas",0),
            "images":[{"name":c["name"],"image":image(c["image"])} for c in template["spec"]["containers"]],
        })

    # Match controller UIDs, not labels or name prefixes. Include old replicas
    # and stand-alone running pods even when the Deployment has disappeared.
    sets = {obj["metadata"]["uid"]:controller(obj["metadata"],"Deployment")
            for obj in objects("replicasets.apps")}
    result["running"] = []
    for obj in objects("pods"):
        meta, status = obj["metadata"], obj.get("status",{})
        if status.get("phase") != "Running": continue
        deployment = deployments.get(sets.get(controller(meta,"ReplicaSet")))
        for container in status.get("containerStatuses",[]):
            if container.get("state",{}).get("running") is None: continue
            result["running"].append({
                "pod":meta["name"], "deployment":deployment, "container":container["name"],
                "rolloutId":meta.get("labels",{}).get("goverun.io/rollout"),
                "imageId":image(container.get("imageID")), "ready":container.get("ready",False),
                "terminating":bool(meta.get("deletionTimestamp")),
            })
    return result


def close_access(t,app):
    login="pool_"+app
    t.sql(f"""BEGIN;
      UPDATE rootcx_system.orm_contracts SET enabled=false WHERE app_id='{app}';
      UPDATE pooled.routes SET enabled=false WHERE installation IN (SELECT id FROM rootcx_system.app_installations WHERE app_id='{app}');
      UPDATE pooled.commands SET deadline=least(deadline,now()) WHERE xid IS NULL AND installation IN (SELECT id FROM rootcx_system.app_installations WHERE app_id='{app}');
      DELETE FROM pooled.workloads WHERE installation IN (SELECT id FROM rootcx_system.app_installations WHERE app_id='{app}');
      DO $$ BEGIN IF EXISTS(SELECT FROM pg_roles WHERE rolname='{login}') THEN
        IF shobj_description((SELECT oid FROM pg_roles WHERE rolname='{login}'),'pg_authid') IS DISTINCT FROM 'RootCX native workload' THEN RAISE EXCEPTION 'role name occupied'; END IF;
        ALTER ROLE "{login}" NOLOGIN PASSWORD NULL;
      END IF; END $$; COMMIT;
      SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE usename='{login}';""")


def direct_policy(path):
    routes = json.loads(path.read_text())
    if not isinstance(routes, dict) or not routes:
        raise ValueError("expected an operator policy by method and application path")
    for route, rule in routes.items():
        if not re.fullmatch(r"(GET|POST|PUT|PATCH|DELETE) [a-zA-Z0-9_-]+(?:/[a-zA-Z0-9_-]+)*", route):
            raise ValueError("invalid delegated route")
        if not isinstance(rule, dict) or rule.keys() - {"permissions", "agents", "workflows", "tools", "files"}:
            raise ValueError("unknown direct service rule")
        if not isinstance(rule.get("files", False), bool):
            raise ValueError("files must be boolean")
        for field in ("permissions", "agents", "workflows", "tools"):
            items = rule.get(field, [])
            if not isinstance(items, list) or not all(isinstance(item, str) for item in items):
                raise ValueError("expected a list of strings for " + field)
        for agent in rule.get("agents", []):
            checked(agent, ID)
        for workflow in rule.get("workflows", []):
            UUID(workflow)
        if set(rule.get("tools", [])) - {"list_actions", "describe_app"}:
            raise ValueError("unsupported delegated tool")
        for perm in rule.get("permissions", []):
            if not re.fullmatch(r"tool:(?:query_data|list_actions|describe_app)|app:[a-z][a-z0-9_]*:(?:invoke|files:read:(?:own|\*)|[a-z][a-z0-9_]*\.read(?:\.own)?)", perm):
                raise ValueError("delegation requires explicit read or invoke permissions")
    return routes


LIVE_REVIEW = """d.actor<>d.reviewer
    AND (NOT jsonb_path_exists(d.contract,'$.tables.*.provision')
        OR rootcx_system.has_permission(d.reviewer,'admin:workloads.identities')
        OR rootcx_system.has_permission(d.reviewer,'admin:workloads.identities:'||d.app_id))
    AND NOT EXISTS (
    SELECT FROM (VALUES(d.actor,'admin:workloads.deploy'),(d.reviewer,'admin:workloads.approve')) p(uid,perm)
    WHERE NOT EXISTS (SELECT FROM rootcx_system.users u
        WHERE u.id=p.uid AND u.disabled_at IS NULL AND u.kind='human' AND NOT u.is_system
          AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
          AND (rootcx_system.has_permission(u.id,p.perm)
               OR rootcx_system.has_permission(u.id,p.perm||':'||d.app_id))))"""


def wait_for_image(t, request_id):
    # Keep the existing app available until the approved archive reaches the registry.
    deadline = time.monotonic() + 180
    while True:
        state = t.sql(f"""SELECT CASE
          WHEN NOT rootcx_system.delivery_allowed(d.id) THEN 'denied'
          WHEN d.build_id IS NULL OR b.published_at IS NOT NULL THEN 'ready'
          ELSE 'wait' END FROM rootcx_system.oci_deployments d
          LEFT JOIN rootcx_system.source_builds b ON b.id=d.build_id
          WHERE d.id='{UUID(str(request_id))}'""")
        if state == 'ready':
            return
        if state != 'wait' or time.monotonic() >= deadline:
            raise RuntimeError("release denied or staged image unavailable")
        time.sleep(2)


def final_gate(request_id, app):
    if not request_id:
        return ""
    return f"""DO $$ BEGIN
      UPDATE rootcx_system.oci_deployments d SET state='deployed',finished_at=clock_timestamp()
      WHERE d.id='{UUID(str(request_id))}' AND d.app_id='{app}'
        AND rootcx_system.delivery_allowed(d.id)
        AND (d.build_id IS NULL OR EXISTS (SELECT FROM rootcx_system.source_builds b
             WHERE b.id=d.build_id AND b.published_at IS NOT NULL))
        AND (d.contract IS NULL OR EXISTS (SELECT FROM rootcx_system.orm_revisions r
             WHERE r.id=d.id AND r.app_id=d.app_id AND r.plan=d.plan AND r.digest=d.digest
               AND r.actor=d.actor AND r.reviewer=d.reviewer AND r.executor=d.operator_id));
      IF NOT FOUND THEN RAISE EXCEPTION 'Deployment expired or authority withdrawn'; END IF;
    END $$;"""


def activate(t,app,secret,address,grants,callbacks,policy,revision=None,request_id=None):
    login="pool_"+app
    if not grants:
        if policy:
            raise ValueError("HTTP-only workloads do not receive direct API credentials")
        deployment = f"'{UUID(str(request_id))}'::uuid" if request_id else "NULL::uuid"
        installed = t.sql(f"""BEGIN; INSERT INTO pooled.workloads(installation,address,deployment_id)
            SELECT id,'{address}'::inet,{deployment}
            FROM rootcx_system.app_installations WHERE app_id='{app}' AND active RETURNING installation;
            DO $$ BEGIN IF NOT EXISTS (SELECT FROM pooled.workloads w JOIN rootcx_system.app_installations i
              ON i.id=w.installation WHERE i.app_id='{app}' AND i.active)
              THEN RAISE EXCEPTION 'active installation required'; END IF; END $$;
            {final_gate(request_id,app)} COMMIT;""")
        if not installed:
            raise RuntimeError("active installation required")
        return
    sql=[f"""BEGIN;
      DO $$ BEGIN
      IF NOT EXISTS(SELECT FROM pg_roles WHERE rolname='{login}') THEN
        CREATE ROLE "{login}" NOLOGIN NOSUPERUSER NOBYPASSRLS NOINHERIT;
        COMMENT ON ROLE "{login}" IS 'RootCX native workload';
      ELSIF NOT EXISTS(SELECT FROM pg_roles r WHERE r.rolname='{login}'
        AND NOT (r.rolsuper OR r.rolbypassrls OR r.rolinherit OR r.rolcreaterole OR r.rolcreatedb OR r.rolreplication)
        AND NOT EXISTS(SELECT FROM pg_auth_members m WHERE m.member=r.oid OR m.roleid=r.oid)
        AND shobj_description(r.oid,'pg_authid')='RootCX native workload')
      THEN RAISE EXCEPTION 'Unexpected workload role or membership';
      END IF; END $$;
      ALTER ROLE "{login}" LOGIN PASSWORD '{secret}';
      GRANT USAGE ON SCHEMA pooled,rootcx_system,"{app}" TO "{login}";
      GRANT EXECUTE ON FUNCTION pooled.bind(text),pooled.live(),pooled.target(),rootcx_system.check_access(text),
        rootcx_system.check_cross_app_access(text),rootcx_system.check_publication_access(text),
        rootcx_system.check_approved_action_access(text) TO "{login}";
      DO $$ DECLARE tab record; BEGIN FOR tab IN SELECT c.oid::regclass rel,
        string_agg(quote_ident(a.attname),',') cols FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
        JOIN pg_attribute a ON c.oid=a.attrelid AND a.attnum>0 AND NOT a.attisdropped
        WHERE n.nspname='{app}' AND c.relkind IN ('r','p') GROUP BY c.oid LOOP
        EXECUTE format('REVOKE ALL PRIVILEGES (%s) ON %s FROM %I',tab.cols,tab.rel,'{login}');
        EXECUTE format('REVOKE ALL PRIVILEGES ON %s FROM %I',tab.rel,'{login}');
        EXECUTE format('DROP POLICY IF EXISTS rootcx_native_insert ON %s',tab.rel);
        EXECUTE format('DROP POLICY IF EXISTS rootcx_native_delete ON %s',tab.rel);
        EXECUTE format('DROP POLICY IF EXISTS rootcx_native_request ON %s',tab.rel);
        EXECUTE format('DROP TRIGGER IF EXISTS rootcx_native_effect ON %s',tab.rel);
        EXECUTE format('DROP TRIGGER IF EXISTS rootcx_native_columns ON %s',tab.rel);
      END LOOP; END $$;
      INSERT INTO pooled.workloads SELECT id,'{address}'::inet FROM rootcx_system.app_installations WHERE app_id='{app}' AND active;
      DO $$ BEGIN IF NOT EXISTS (SELECT FROM pooled.workloads w JOIN rootcx_system.app_installations i ON i.id=w.installation WHERE i.app_id='{app}' AND i.active) THEN RAISE EXCEPTION 'active installation required'; END IF; END $$;"""]
    if revision and callbacks:
        raise ValueError("ORM revisions do not expose native callbacks")
    scope = "(SELECT pooled.target()) IS NULL"
    if not revision:
        scope = f"({scope} OR id=(SELECT pooled.target()))"
    for entity,(selected,updated,inserted,deleted) in grants.items():
        tab=f'"{app}"."{entity}"'
        if not selected:
            if not revision or updated or inserted or deleted:
                raise ValueError("invalid protected projection")
            sql.append(f'CREATE POLICY rootcx_native_request ON {tab} AS RESTRICTIVE TO "{login}" USING (false) WITH CHECK (false);')
            continue
        names=lambda seq:",".join('"'+n+'"' for n in seq)
        sql.append(f"""DO $$ BEGIN IF NOT EXISTS (SELECT FROM pg_class WHERE oid='{tab}'::regclass AND relrowsecurity AND relforcerowsecurity AND EXISTS
        (SELECT FROM pg_policy WHERE polrelid=pg_class.oid AND polpermissive)) THEN RAISE EXCEPTION 'canonical row policy required'; END IF; END $$;
        GRANT SELECT ({names(selected)}) ON {tab} TO "{login}";
        CREATE POLICY rootcx_native_request ON {tab} AS RESTRICTIVE TO "{login}" USING
        ((SELECT pooled.live()) AND {scope})
        WITH CHECK ((SELECT pooled.live()) AND {scope});""")
        if inserted:
            sql.append(f'GRANT INSERT ({names(inserted)}) ON {tab} TO "{login}"; CREATE POLICY rootcx_native_insert ON {tab} AS RESTRICTIVE FOR INSERT TO "{login}" WITH CHECK ((SELECT pooled.target()) IS NULL);')
        if deleted:
            sql.append(f'GRANT DELETE ON {tab} TO "{login}"; CREATE POLICY rootcx_native_delete ON {tab} AS RESTRICTIVE FOR DELETE TO "{login}" USING ((SELECT pooled.target()) IS NULL);')
        if updated:
            sql.append(f"""GRANT UPDATE ({names(updated)}) ON {tab} TO "{login}";
            CREATE TRIGGER rootcx_native_columns BEFORE UPDATE ON {tab} FOR EACH ROW EXECUTE FUNCTION pooled.check_columns();
            CREATE CONSTRAINT TRIGGER rootcx_native_effect AFTER UPDATE ON {tab} DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION pooled.check_effect();""")
    if policy:
        encoded = base64.b64encode(json.dumps(policy).encode()).decode()
        sql.append(f"""INSERT INTO pooled.direct_policies(installation,routes)
            SELECT w.installation,convert_from(decode('{encoded}','base64'),'UTF8')::jsonb
            FROM pooled.workloads w JOIN rootcx_system.app_installations i ON i.id=w.installation
            WHERE i.app_id='{app}' AND i.active;""")
    for method,(entity,field) in callbacks.items():
        sql.append(f"""INSERT INTO pooled.routes (installation,method,entity,write_field,address,enabled)
          SELECT installation,'{method}','{entity}','{field}',address,true FROM pooled.workloads w JOIN rootcx_system.app_installations i ON i.id=w.installation WHERE i.app_id='{app}'
          ON CONFLICT(installation,method) DO UPDATE SET address=EXCLUDED.address,enabled=true
          WHERE pooled.routes.entity=EXCLUDED.entity AND pooled.routes.write_field=EXCLUDED.write_field;
          DO $$ BEGIN IF NOT EXISTS (SELECT FROM pooled.routes r JOIN rootcx_system.app_installations i ON i.id=r.installation
           WHERE i.app_id='{app}' AND i.active AND r.method='{method}' AND r.enabled) THEN RAISE EXCEPTION 'incompatible callback registration'; END IF; END $$;""")
    if revision:
        revision=UUID(str(revision))
        # Open the projection and mark the deployment live atomically. A
        # crash before COMMIT never makes a partially deployed schema usable.
        sql.append(f"""GRANT EXECUTE ON FUNCTION rootcx_system.orm_enabled(text),rootcx_system.orm_customer_id(text) TO "{login}";
          DO $$ BEGIN
            UPDATE rootcx_system.orm_contracts SET enabled=true WHERE app_id='{app}' AND revision='{revision}';
            IF NOT FOUND THEN RAISE EXCEPTION 'Stale revision'; END IF;
          END $$;""")
    sql.append(final_gate(request_id or revision,app))
    sql.append("COMMIT;")
    t.sql("\n".join(sql))


def claim(t, app, image, *, deployment, require_build=False):
    """Only operator-owned input selects the image repository, chart and grants."""
    digest = image.rpartition("@")[2]
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise ValueError("the operator must approve an immutable image")
    result = t.sql(f"""WITH decision AS (
        SELECT id, CASE
          WHEN expires_at<=clock_timestamp() THEN 'expired'
          WHEN digest='{digest}' AND (NOT {str(require_build).lower()} OR EXISTS (
              SELECT FROM rootcx_system.source_builds b WHERE b.id=d.build_id AND b.actor=d.actor
                AND b.request_id=d.request_id AND b.digest=d.digest AND b.app_id=d.app_id AND b.state='ready'
          )) AND ((d.contract IS NOT NULL AND {LIVE_REVIEW}) OR (d.contract IS NULL AND EXISTS (
            SELECT 1 FROM rootcx_system.users u WHERE u.id=d.actor AND u.disabled_at IS NULL
              AND NOT EXISTS (SELECT FROM rootcx_system.public_execution_principals WHERE user_id=u.id)
              AND (rootcx_system.has_permission(u.id, 'admin:workloads.deploy:{app}')
                OR rootcx_system.has_permission(u.id, 'admin:workloads.deploy'))
          ))) THEN 'applying' ELSE 'denied' END result
        FROM rootcx_system.oci_deployments d WHERE app_id='{app}' AND id='{UUID(str(deployment))}' AND state='pending'
          AND (contract IS NULL OR reviewer IS NOT NULL OR expires_at<=clock_timestamp()) FOR UPDATE
      )
      UPDATE rootcx_system.oci_deployments d SET state=decision.result,
        finished_at=CASE WHEN decision.result<>'applying' THEN clock_timestamp() END
      FROM decision WHERE d.id=decision.id RETURNING d.id,d.state;""")
    if not result:
        return None
    request_id, state = result.split("|")
    print(request_id, state, flush=True)
    return UUID(request_id) if state == "applying" else None


def fail_deployment(t, request_id):
    state = "failed"
    if not t.sql(f"""UPDATE rootcx_system.oci_deployments SET state='{state}', finished_at=clock_timestamp()
        WHERE id='{UUID(str(request_id))}' AND state='applying' RETURNING id;"""):
        raise RuntimeError("check the operator journal before retrying")
    print(request_id, state, flush=True)


def ready_address(config, deployment, service, pods, slices):
    desired = config["replicas"]
    selector = {"component":"application", "execution":config["appId"]+"-pool", "goverun.io/rollout":config["rolloutId"]}
    spec, status = deployment["spec"], deployment.get("status", {})
    if service["spec"].get("selector") != selector or spec.get("replicas") != desired:
        raise RuntimeError("workload selector or replica count does not match the rollout")
    if not selector.items() <= spec["template"]["metadata"]["labels"].items():
        raise RuntimeError("unexpected workload revision")
    if (status.get("observedGeneration") != deployment["metadata"]["generation"]
        or any(status.get(k) != desired for k in ("replicas","readyReplicas","updatedReplicas","availableReplicas"))):
        return None

    # A terminating pod still has the workload's mTLS identity. Wait for old
    # pods to leave as well as for the new revision's endpoints to propagate.
    expected = {}
    for pod in pods:
        meta, state = pod["metadata"], pod.get("status",{})
        if state.get("phase") in ("Failed","Succeeded"): continue
        if (meta.get("deletionTimestamp") or not selector.items() <= meta["labels"].items()
            or state.get("phase") != "Running" or not any(c["type"]=="Ready" and c["status"]=="True"
                                                         for c in state.get("conditions",[]))):
            return None
        if config.get("runtimeClassName") and pod["spec"].get("runtimeClassName") != config["runtimeClassName"]:
            raise RuntimeError("pod is missing the approved application sandbox")
        images = {c["name"]:c["image"] for c in pod["spec"]["containers"]}
        if images.get("app") != config["image"] or images.get("connector") != config["connectorImage"]:
            raise RuntimeError("unexpected workload image")
        expected[meta["uid"]] = {ip["ip"] for ip in state.get("podIPs",[])}
    if len(expected) != desired: return None

    address = ipaddress.ip_address(service["spec"]["clusterIP"])
    ready = set()
    for group in slices:
        if group["addressType"] != f"IPv{address.version}": continue
        if not any(p.get("port")==8443 and p.get("protocol")=="TCP" for p in group.get("ports",[])):
            return None
        for endpoint in group.get("endpoints",[]):
            ref, checks = endpoint.get("targetRef",{}), endpoint.get("conditions",{})
            uid = ref.get("uid")
            if (ref.get("kind")!="Pod" or uid not in expected or checks.get("ready") is not True
                or checks.get("terminating") or checks.get("serving") is False
                or not endpoint.get("addresses") or not set(endpoint["addresses"]) <= expected[uid]):
                return None
            ready.add(uid)
    return str(address) if ready == expected.keys() else None


def verify_rollout(t, release, config, lock_uid):
    # Helm submits the release once. Only observations can be retried after
    # loss of the Kubernetes API. Never repeat an approval, SQL change or write.
    deadline = time.monotonic() + 330

    def get(kind,*args):
        return json.loads(t.read("get",kind,*args,"-o","json","--request-timeout=10s"))

    def observe():
        deployment = get("deployment",release)
        if deployment["spec"].get("paused"):
            raise RuntimeError("rollout paused; access stays closed")
        status = deployment.get("status", {})
        if status.get("observedGeneration") != deployment["metadata"]["generation"]:
            return None
        if any(c.get("reason") == "ProgressDeadlineExceeded" for c in status.get("conditions", [])):
            raise RuntimeError("rollout exceeded its progress deadline; access stays closed")
        if status.get("availableReplicas") != config["replicas"]:
            return None
        return ready_address(config, deployment, get("service",release),
            get("pods","-l","component=application,execution="+config["appId"]+"-pool")["items"],
            get("endpointslices.discovery.k8s.io","-l","kubernetes.io/service-name="+release)["items"])

    interrupted = False
    while time.monotonic() < deadline:
        try:
            address = observe()
            owner = get("configmap","rootcx-onprem-operation")["metadata"]
            if owner["uid"] != lock_uid or owner.get("deletionTimestamp"):
                raise RuntimeError("operator lock changed; access stays closed")
            if address and time.monotonic() < deadline:
                return address
        except subprocess.CalledProcessError:
            if not interrupted:
                print("Waiting for the Kubernetes API to confirm the rollout…",file=sys.stderr)
                interrupted = True
        time.sleep(2)
    raise RuntimeError("waiting for all reviewed pods and ready Service endpoints timed out; access stays closed")


def run(args):
    t=Tenant(args)
    if args.action == "inventory":
        if not args.kubeconfig or not args.context or not re.fullmatch(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?",args.namespace):
            raise SystemExit("Supply an explicit kubeconfig, context and namespace.")
        try:
            print(json.dumps(inventory(t,args.namespace),indent=2))
        except (OSError, subprocess.SubprocessError, LookupError, TypeError, ValueError, AttributeError):
            raise SystemExit("Cannot read tenant inventory. Check the Core schema, database access and Kubernetes list permissions.") from None
        return
    if args.action in ("deploy", "sync"):
        app,manifest,work,grants,callbacks=package(args.directory)
        # Render and validate before touching an installed version.
        address=str(ipaddress.ip_address(t.read("get","service","core","-o","jsonpath={.spec.clusterIP}")))
        tenant = json.loads(t.read("get","svc","core","-o","json"))["metadata"]["annotations"]["meta.helm.sh/release-name"]
        values=json.loads(subprocess.check_output(t.h+["get","values",tenant,"--all","-o","json"]))
        if args.action == "sync" and not values.get("delivery"):
            raise ValueError("enable delivery in the tenant chart first")
        if values.get("maintenance"):
            raise ValueError("tenant is in maintenance")
        config={"appId":app,"rolloutId":secrets.token_hex(16),"replicas":args.replicas,"image":work["image"],"connectorImage":values["connectorImage"],"localImages":values["localImages"],
                "gatewayIP":address,"sqlAccess":bool(grants),"command":work.get("command",[]),"arguments":work.get("arguments",[])}
        config["webIngress"] = values.get("webIngress") or {}
        config["podIdentity"] = values.get("podIdentity", "fixed")
        isolation = values.get("isolation", {"profile":"standard"})
        if isolation["profile"] == "hardened":
            config["runtimeClassName"] = isolation.get("runtimeClassName")
            if not config["runtimeClassName"]:
                raise ValueError("hardened isolation requires an application sandbox")
        elif isolation["profile"] != "standard":
            raise ValueError("unknown application isolation profile")
        builds=values.get("builds") or {}
        if args.action=="sync":
            if builds.get("requireSourceApproval") and not args.source_sha256:
                raise ValueError("supply --source-sha256 from a trusted checkout")
            if args.source_sha256 and not re.fullmatch("[a-f0-9]{64}", args.source_sha256):
                raise ValueError("invalid approved source hash")
        if builds.get("enabled") and not builds.get("allowExternalImages") and args.action=="deploy":
            raise ValueError("use sync to activate an approved Goverun build")
        if builds.get("enabled") and builds.get("pullSecret"):
            config["pullSecret"]=builds["pullSecret"]
        policy = direct_policy(args.direct_policy) if args.direct_policy else None
        if policy:
            if not grants: raise ValueError("direct API requires a governed data contract")
            if values.get("directApi") is not True:
                raise ValueError("direct API disabled for this tenant")
            config["directApi"] = True
            t.read("get", "secret", "rx-" + app.replace("_", "-") + "-direct", "-o", "name")
        if not args.chart:
            raise ValueError("supply --chart with the workload package")
        chart=str(args.chart)
        release="rx-"+app.replace("_","-")
        subprocess.run(t.h+["template",release,chart,"-f","-"],input=json.dumps(config),text=True,stdout=subprocess.DEVNULL,check=True)
        t.read("get","secret",release+"-tls","-o","name")
        token=args.token_file.read_text().strip()
        if not token: raise ValueError("empty operator token")
    else:
        app=checked(args.app_id,ID)
        release="rx-"+app.replace("_","-")
    lock="rootcx-onprem-operation"
    request_id = None
    uid = t.read("create","configmap",lock,"--from-literal=operation="+args.action,"-o","jsonpath={.metadata.uid}")
    try:
        # Interrupting an upgrade leaves native access closed until reconciled.
        if args.action in ("deploy", "sync"):
            if args.action == "sync":
                require_build = builds.get("enabled") and not builds.get("allowExternalImages")
                if require_build and work["image"].partition("@")[0] != builds["repositoryPrefix"]+"/"+app.replace("_","-"):
                    raise ValueError("use the tenant build repository for this app")
                request_id = claim(t, app, work["image"], deployment=args.deployment, require_build=bool(require_build))
                if not request_id:
                    raise ValueError("deployment unavailable, denied, expired or awaiting review")
                approved = t.delivery(app,request_id,work["image"],token,"authorize",
                                      source_sha256=args.source_sha256)
                if UUID(approved["id"]) != request_id:
                    raise RuntimeError("unexpected deployment approval")
                wait_for_image(t,request_id)
                config["rolloutId"]=request_id.hex
            reviewed = request_id and t.sql(
                f"SELECT contract IS NOT NULL FROM rootcx_system.oci_deployments WHERE id='{request_id}'"
            ) == "t"
            if reviewed:
                if set(work)!={"image"} or (args.directory/"manifest.json").exists() or policy:
                    raise ValueError("use only workload.json with the approved image for ORM deployments")
                config["sqlAccess"]=True
                subprocess.run(t.h+["template",release,chart,"-f","-"],input=json.dumps(config),text=True,
                               stdout=subprocess.DEVNULL,check=True)
                # Core verifies all three identities before atomically retiring
                # the previous installation and disabling the new revision.
                grants=t.apply_reviewed(app,request_id,work["image"],token)
            elif t.sql(f"SELECT EXISTS(SELECT FROM rootcx_system.orm_contracts WHERE app_id='{app}')")=="t":
                raise ValueError("a reviewed schema is required")
            close_access(t,app)
            if not reviewed:
                t.manifest(manifest,token)
            secret=t.credentials("pool_"+app,remove=not grants)
            subprocess.run(t.h+["upgrade","--install",release,chart,"-f","-","--timeout","4m"],
                           input=json.dumps(config),text=True,check=True)
            address=verify_rollout(t,release,config,uid)
            activate(t,app,secret,address,grants,callbacks,policy,request_id if reviewed else None,request_id)
            if request_id:
                print(request_id, "deployed", flush=True)
                request_id=None
        else:
            t.sql(f"""UPDATE rootcx_system.oci_deployments SET state='denied',finished_at=clock_timestamp()
               WHERE app_id='{app}' AND state IN ('pending','applying');""")
            close_access(t,app)
            t.credentials("pool_"+app,remove=True)
            subprocess.run(t.h+["uninstall",release,"--ignore-not-found","--wait"],check=True)
    except Exception:
        if request_id:
            fail_deployment(t, request_id)
        raise
    finally:
        if uid == t.read("get","configmap",lock,"-o","jsonpath={.metadata.uid}"):
            t.read("delete","configmap",lock)


def main():
    parser=argparse.ArgumentParser(prog="goverun operator" if "__file__" in globals() else "rootcx onprem")
    for field in ("kubeconfig","context","namespace"): parser.add_argument("--"+field,required=True)
    sub=parser.add_subparsers(dest="action",required=True)
    sub.add_parser("inventory",help="Report Core registrations and observed Kubernetes workloads as JSON")
    dep=argparse.ArgumentParser(add_help=False)
    dep.add_argument("directory",type=Path)
    dep.add_argument("--direct-policy", type=Path, help="Operator-approved direct API grants by route")
    dep.add_argument("--replicas",type=int,choices=(1,2),default=1,help="Shared pods for a stateless application")
    bundled = Path(__file__).with_name("goverun-workload.tgz") if "__file__" in globals() else None
    dep.add_argument("--chart",type=Path,default=bundled if bundled and bundled.exists() else None)
    dep.add_argument("--token-file",required=True,type=Path)
    sub.add_parser("deploy", parents=[dep], help="Install an approved package as operator")
    sync=sub.add_parser("sync", parents=[dep], help="Apply a matching user request for an operator-approved package")
    sync.add_argument("--deployment",type=UUID,required=True,help="Approve this exact pending deployment once")
    sync.add_argument("--source-sha256",help="Hash from a trusted checkout using goverun source-hash")
    rem=sub.add_parser("revoke")
    rem.add_argument("app_id")
    args=parser.parse_args()
    try:
        run(args)
    except (ValueError, RuntimeError) as error:
        raise SystemExit(str(error)) from None


if __name__=="__main__":
    main()
