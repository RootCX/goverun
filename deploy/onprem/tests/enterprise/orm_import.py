"""Prove the CLI / API / operator / ORM path against a private kind tenant."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import time
from urllib.error import HTTPError
from urllib.parse import parse_qs, urlsplit
from urllib.request import Request, urlopen
from uuid import UUID, uuid4

from profile import Profile, ROOT, image


@contextmanager
def development(state):
    """Only this disposable dev database receives ORM migrations."""
    name = (state / "name").read_text().strip()
    assert re.fullmatch("rootcx-poc-[a-f0-9]{12}", name)
    db = name + "-dev"
    password = uuid4().hex
    run = ["docker", "run", "--pull=never", "--rm"]
    subprocess.run(run + ["-d", "--name", db, "--tmpfs", "/data:rw,size=256m",
        "-p", "127.0.0.1::5432", "-e", "POSTGRES_DB=development", "-e", "POSTGRES_PASSWORD="+password,
        "-e", "PGDATA=/data/pgdata", "--entrypoint", "/pg-entrypoint.sh",
        "ghcr.io/rootcx/postgresql@sha256:0b6588e34adb8ba0b34b87cb9799e0b1c6d56fec6397a8b0fb1a3874dd523c4d"],
        check=True, stdout=subprocess.DEVNULL)
    try:
        addr = subprocess.check_output(["docker","port",db,"5432"],text=True).strip()
        assert re.fullmatch(r"127\.0\.0\.1:\d+",addr)
        url = f"postgresql://postgres:{password}@{addr}/development"
        env = dict(PATH=os.environ["PATH"], PGHOST="127.0.0.1", PGPORT=addr.split(":")[1],
                   PGUSER="postgres", PGDATABASE="development", PGPASSWORD=password)
        def sql(statement, **options):
            return subprocess.run(["psql", "-XqAtw", "-v", "ON_ERROR_STOP=1", "-c", statement],
                                  env=env, **options)

        for _ in range(60):
            if sql("SELECT 1", capture_output=True).returncode == 0:
                break
            time.sleep(.5)
        else:
            raise RuntimeError("development PostgreSQL never became ready")
        subprocess.run(run+["--network","container:"+db,"-e","DATABASE_URL",
            "goverun-claims:development-"+name, "python3","/app.py","migrate"],
            env=dict(os.environ,DATABASE_URL=f"postgresql://postgres:{password}@127.0.0.1:5432/development"),check=True)
        sql("INSERT INTO expenses(employee_id,title) VALUES(gen_random_uuid(),'dev row')", check=True)
        yield url, lambda statement: sql(statement, check=True)
    finally:
        subprocess.run(["docker","stop",db],stdout=subprocess.DEVNULL,check=True)


@contextmanager
def endpoint(p):
    with subprocess.Popen(p.k+["port-forward","--address=127.0.0.1","service/core",":9100"],
                          stdout=subprocess.PIPE,text=True) as tunnel:
        try:
            port = int(re.search(r"127[.]0[.]0[.]1:(\d+)",tunnel.stdout.readline())[1])
            # Drain kubectl's connection notices during the concurrent checks.
            threading.Thread(target=tunnel.stdout.read,daemon=True).start()
            yield f"http://127.0.0.1:{port}"
        finally:
            tunnel.terminate()


def exercise(p, server, admin, run, concurrency):
    """Each subject has one row. No SQLAlchemy query filters by employee."""
    def call(path, body, token=None):
        headers={"Content-Type":"application/json"}
        if token:
            headers["Authorization"]="Bearer "+token
        request=Request(server+"/api/v1/"+path,data=json.dumps(body).encode(),headers=headers)
        try:
            with urlopen(request,timeout=30) as resp:
                return json.load(resp)
        except HTTPError as exc:
            raise RuntimeError(f"{path} returned {exc.code}") from None

    modes = {"edit":["read.own","update.own"],"own":["read.own"],"all":["read"],"empty":[]}
    for mode, rights in modes.items():
        call("roles",{"name":run+mode,"permissions":["app:claims:invoke"]+
            ["app:claims:expenses."+k for k in rights]},admin)

    def enroll(i):
        mode=list(modes)[i%4]
        data=call("auth/magic-link/generate",{"email":f"{run}{i}@poc.invalid","roles":[run+mode]},admin)
        raw=parse_qs(urlsplit(data["magicLinkUrl"]).query)["token"][0]
        user=call("auth/magic-link/consume",{"token":raw})
        return mode,str(UUID(user["user"]["id"])),user["accessToken"],str(uuid4()),f"claim-{i:03d}"

    with ThreadPoolExecutor(6) as workers:
        users=list(workers.map(enroll,range(200)))
    values=",".join(f"('{row}','{uid}','{label}','private')" for _,uid,_,row,label in users)
    p.t.sql("INSERT INTO claims.expenses(id,employee_id,title,internal_note) VALUES "+values)
    path="native/pooled/claims/op"
    def read(subject):
        mode,_,token,_,label=subject
        # A v2 user scope remains private even under the broad read grant.
        expected={"all":[label],"edit":[label],"own":[label],"empty":[]}
        assert call(path,{"op":"list"},token)=={"rows":expected[mode]}, mode
    def write(i):
        mode,_,token,row,label=users[i]
        peer=users[(i+1)%200][3]
        assert call(path,{"op":"rename","id":peer,"title":"forbidden"},token)=={"changed":0}
        assert call(path,{"op":"rename","id":row,"title":label+"-ok"},token)=={"changed":int(mode=="edit")}
    barrier = threading.Barrier(concurrency, timeout=30)
    def measured_read(subject):
        barrier.wait()
        start = time.monotonic()
        read(subject)
        return start, time.monotonic()
    with ThreadPoolExecutor(concurrency) as workers:
        samples = list(workers.map(measured_read,users))
        list(workers.map(write,range(200)))
    latency = sorted(1000*(b-a) for a,b in samples)
    peak = max(sum(a <= t < b for a,b in samples) for t,_ in samples)
    assert p.t.sql("SELECT count(*) FROM claims.expenses WHERE title LIKE '%-ok'")=="50"
    assert p.t.sql("SELECT count(*) FROM claims.expenses WHERE title='forbidden'")=="0"
    assert p.t.sql("""SELECT count(*) FROM rootcx_system.audit_log a
        JOIN pooled.http_audit h ON a.trigger_ref=h.trace::text AND a.actor_uid=h.actor
        WHERE table_schema='claims' AND operation='UPDATE' AND NOT (new_record ? 'internal_note')
        AND h.status=200 AND h.finished_at IS NOT NULL""")=="50"
    return {"employees":len(users),"peak_client_reads":peak, "read_p95_ms":round(latency[189],2),
            "tenant":p.ns,"profiles":{k:50 for k in modes},"http_calls":600,
            "foreign_writes_blocked":200,"audited_updates":50,"unexpected_rows":0}


def verify(state, tenant):
    assert tenant in ("rootcx-poc-a","rootcx-poc-b")
    p=Profile(state,tenant)
    run="claims"+uuid4().hex[:8]
    app="claims"
    ref=image("goverun-claims:qualification")
    admin=p.refresh_token().read_text()
    people=[]
    for role,permission in [("developer","deploy"),("reviewer","approve"),("importer","import")]:
        who=p.t.invite(role+run,admin)
        p.t.api("/api/v1/roles",{"name":run+role,"permissions":["admin:workloads."+permission+":claims"]},admin)
        p.t.api("/api/v1/roles/assign",{"userId":who["user"]["id"],"role":run+role},admin)
        people.append(who["accessToken"])
    lea,reviewer,importer=people
    package=p.private/app
    package.mkdir(exist_ok=True)
    (package/"workload.json").write_text(json.dumps({"image":ref}))
    p.app_tls(app)
    def sync(rid):
        p.operate("sync",package,"--deployment",rid,"--chart",p.app_chart,"--token-file",p.refresh_token())
    with development(state) as (dev,sql), endpoint(p) as server, tempfile.TemporaryDirectory() as work:
        cli=[os.environ.get("GOVERUN_TEST_CLI",str(ROOT/"target/debug/goverun"))]
        env={"PATH":os.environ["PATH"],"HOME":work,"KUBECONFIG":os.devnull,"GOVERUN_DEV_DATABASE_URL":dev}
        subprocess.run(cli+["inspect",work,"--app",app],env=env,check=True)
        policy=Path(work)/"governance.json"
        rules=json.loads(policy.read_text())
        table=rules["tables"]["expenses"]
        assert table["owner"]=="employee_id" and "columns" not in table and not table["select"]
        table.update(select=["title"],insert=["employee_id","title"],update=["title"])
        policy.write_text(json.dumps(rules))
        def employee(token,*args,error=None):
            r=subprocess.run(cli+list(args)+["--app",app,"--server",server],env=dict(env,GOVERUN_TOKEN=token),
                             cwd=work,capture_output=True,text=True,timeout=35)
            assert dev not in r.stdout+r.stderr and "dev row" not in r.stdout+r.stderr
            if error:
                assert r.returncode and error in r.stderr, r.stderr
                return
            assert not r.returncode,r.stderr
            return r.stdout.strip()
        def propose(*options):
            lines=employee(lea,"deploy",work,"--image",ref,*options).splitlines()
            rid=str(UUID(lines[-1].split()[0]))
            review=json.loads(employee(reviewer,"review",rid))
            assert review["id"]==rid and review["plan"] in lines[-2] and ref.endswith(review["image"])
            if options:
                assert review["proposed"]["adoption"] == {
                    "table":"receipts","rows":200,"sha256":hashlib.sha256(batch.read_bytes()).hexdigest()}
                assert "receipt-" not in json.dumps(review)
            return rid,review["plan"]
        rid,plan=propose()
        employee(lea,"approve",rid,"--plan",plan,error="HTTP 403")
        employee(reviewer,"approve",rid,"--plan","0"*64,error="HTTP 409")
        try:
            sync(rid)
        except subprocess.CalledProcessError:
            pass
        else:
            raise AssertionError("an unreviewed deployment must be refused")
        assert p.t.sql("SELECT to_regnamespace('claims') IS NULL")=="t"
        employee(reviewer,"reject",rid,"--plan",plan)
        assert p.t.sql("SELECT state FROM rootcx_system.oci_deployments WHERE id='"+rid+"'")=="denied"
        def release():
            rid,plan=propose()
            employee(reviewer,"approve",rid,"--plan",plan)
            sync(rid)
            assert employee(lea,"status",rid).endswith(" deployed")
            return plan
        initial=release()
        assert p.t.sql("SELECT count(*) FROM claims.expenses")=="0"
        assert p.t.sql("""SELECT relrowsecurity AND relforcerowsecurity AND pg_get_userbyid(relowner)='gv_owner_claims'
            AND NOT has_column_privilege('pool_claims',oid,'internal_note','SELECT')
            AND NOT has_column_privilege('pool_claims',oid,'employee_id','UPDATE')
            AND NOT has_schema_privilege('pool_claims','claims','CREATE')
            FROM pg_class WHERE oid='claims.expenses'::regclass""")=="t"
        pods=p.run("get","pod","-l","execution=claims-pool","-o","name").splitlines()
        assert len(pods)==1
        result=exercise(p,server,admin,run,200 if tenant=="rootcx-poc-b" else 20)
        assert p.run("get","pod","-l","execution=claims-pool","-o","name").splitlines()==pods
        # The second development migration adds a private field, a new related
        # table and a data UPDATE. Only an independently reviewed file may move.
        sql("""ALTER TABLE expenses ADD COLUMN cost_center text;
            UPDATE expenses SET cost_center='dev only';
            CREATE TABLE receipts(id bigserial PRIMARY KEY, employee_id uuid NOT NULL,
                expense_id uuid NOT NULL REFERENCES expenses(id), reference varchar(96) NOT NULL,
                UNIQUE (employee_id,reference))""")
        table["update"]=[]
        rules["tables"]["receipts"]={"scope":"user","owner":"employee_id","select":["reference","expense_id"],
            "insert":["employee_id","reference","expense_id"]}
        policy.write_text(json.dumps(rules))
        rows=json.loads(p.t.sql("""SELECT json_agg(json_build_object('employee_id',employee_id,
            'expense_id',id,'reference','receipt-'||title) ORDER BY title) FROM claims.expenses"""))
        assert len(rows)==200
        batch=Path(work)/"approved.json"
        batch.write_text(json.dumps({"table":"receipts","rows":rows}))
        rid,second=propose("--adoption",str(batch))
        employee(reviewer,"approve",rid,"--plan",second)
        sync(rid)
        assert employee(lea,"status",rid).endswith(" deployed")
        selected=json.loads(p.run("get","svc","rx-claims","-o","json"))["spec"]["selector"]
        assert selected["goverun.io/rollout"]==UUID(rid).hex
        replacements=p.run("get","pod","-l","execution=claims-pool","-o","name").splitlines()
        assert len(replacements)==1 and replacements!=pods
        employee(lea,"import",rid,str(batch),error="HTTP 403")
        original=batch.read_bytes()
        batch.write_bytes(original+b"\n")
        employee(importer,"import",rid,str(batch),error="does not match")
        batch.write_bytes(original)
        # With one missing grant the entire batch has to roll back.
        p.t.sql(f"""UPDATE rootcx_system.rbac_roles SET permissions=array_append(permissions,
            'app:claims:receipts.create.own') WHERE name IN ('{run}edit','{run}own','{run}all')""")
        employee(importer,"import",rid,str(batch),error="HTTP 400")
        assert p.t.sql("SELECT count(*) FROM claims.receipts")=="0"
        p.t.sql(f"""UPDATE rootcx_system.rbac_roles SET permissions=array_append(permissions,
            'app:claims:receipts.create.own') WHERE name='{run}empty'""")
        transfer=json.loads(employee(importer,"import",rid,str(batch)))
        assert transfer["imported"]==200
        employee(importer,"import",rid,str(batch),error="HTTP 409")
        assert p.t.sql("""SELECT count(*) FROM claims.receipts r JOIN claims.expenses e
            ON r.expense_id=e.id AND r.employee_id=e.employee_id""")=="200"
        assert p.t.sql(f"""SELECT count(*) FROM rootcx_system.orm_imports i JOIN rootcx_system.audit_log a
            ON i.trace::text=a.trigger_ref AND i.actor=a.actor_uid
            WHERE i.revision='{rid}' AND a.table_name='receipts' AND a.operation='INSERT'""")=="200"
        result.update(imported_receipts=200,import_audit_rows=200,changed_batch_denied=True,
            unauthorized_import_denied=True,import_rollback=True,exact_replay_denied=True)
        assert initial!=second
        assert p.t.sql("""SELECT count(*) FROM claims.expenses WHERE cost_center IS NULL AND
            NOT has_column_privilege('pool_claims','claims.expenses','cost_center','SELECT') AND
            NOT has_column_privilege('pool_claims','claims.expenses','title','UPDATE')""")=="200"
        sql("ALTER TABLE expenses DROP COLUMN cost_center")
        employee(lea,"deploy",work,"--image",ref,error="HTTP 400")
        assert p.t.sql("SELECT count(*) FROM rootcx_system.orm_revisions WHERE app_id='claims'")=="2"
        p.operate("revoke",app)
        assert p.t.sql("SELECT rootcx_system.orm_enabled('claims')")=="f"
        result.update(orm="SQLAlchemy",pods=1,manual_schema_declarations=0,plans=[initial,second],
            wrong_hash_denied=True,independent_review=True,revoked=True,private_column_denied=True,
            destructive_change_denied=True,development_rows_copied=0)
        return result


if __name__=="__main__":
    state=Path(sys.argv[1])
    stress = sys.argv[2:] == ["--stress"]
    tenant = "rootcx-poc-b" if stress else "rootcx-poc-a"
    output = "orm-import-stress.json" if stress else "orm-import.json"
    (state/output).write_text(json.dumps(verify(state,tenant),indent=2))
