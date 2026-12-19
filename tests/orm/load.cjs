// Test fixture only. Provision one-time codes in the local test database.
// Every subject exchanges a code at each app origin through the actual proxy.
const { execFileSync } = require("node:child_process")
const { randomUUID, randomBytes, createHash } = require("node:crypto")
const assert = require("node:assert/strict")
const http = require("node:http")

if (!/^gvr(test|proxy)[a-z0-9_-]*$/.test(process.env.COMPOSE_PROJECT_NAME || "")) {
  throw Error("Run in a dedicated local Compose project named gvrtest…")
}
function sql(input) {
  return execFileSync(
    "docker",
    [
      "compose",
      "exec",
      "-T",
      "-e",
      "PGPASSWORD=local",
      "postgres",
      "psql",
      "-XqAt",
      "-v",
      "ON_ERROR_STOP=1",
      "-h",
      "127.0.0.1",
      "-U",
      "goverun",
      "-d",
      "goverun",
    ],
    { input, encoding: "utf8", stdio: ["pipe", "pipe", "pipe"] },
  ).trim()
}
const batch = randomUUID().slice(0, 8)
const tables = {claims:"expenses",procurement:"requests",support:"tickets",inventory:"items"}
const roles = ["editor","reader","invoke","revoked"]
const role = group => "orm_" + batch + "_" + roles[group]
const people = Array.from({length:200}, (_,i) => ({
  id:randomUUID(), group:i%4, code:{}, cookie:{}
}))
const agent = new http.Agent({keepAlive:true,maxSockets:200,maxFreeSockets:200})
const port = Number(process.env.TEST_HTTP_PORT)
const traces = []
const reused = new Map()
const expectedWrites = new Set()

function session(u,app) {
  const code = u.code[app] = randomBytes(32).toString("base64url")
  const hash = createHash("sha256").update(code).digest("hex")
  return `INSERT INTO pooled.web_sessions(subject,installation,digest,redeem_by,expires)
    SELECT '${u.id}',id,decode('${hash}','hex'),now()+interval '5 minutes',now()+interval '15 minutes'
    FROM rootcx_system.app_installations WHERE active AND app_id='${app}';`
}

function seed() {
  let input="BEGIN;"
  for (const [app,table] of Object.entries(tables)) {
    assert.equal(sql(`SELECT count(*) FROM ${app}.${table}`),"0","no development rows may cross")
  }
  for(const g of roles.keys()) {
    const permissions = Object.entries(tables).flatMap(([app,table]) => {
      const prefix = "app:"+app+":"
      const grants = [prefix+"invoke"]
      if (g < 2) grants.push(prefix+table+".read.own")
      if (!g) grants.push(prefix+table+".create.own",prefix+table+".update.own")
      return grants
    })
    if (!g) permissions.push("app:claims:receipts.create.own","app:claims:receipts.read.own")
    input+=`INSERT INTO rootcx_system.rbac_roles(name,permissions)
      VALUES('${role(g)}',ARRAY['${permissions.join("','")}']);`
  }
  for (const u of people) {
    input+=`INSERT INTO rootcx_system.users(id,email) VALUES('${u.id}','${u.id}@orm.test');
            INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES('${u.id}','${role(u.group)}');`
    for (const [app,table] of Object.entries(tables)) {
      const extra = app === "support"
        ? [",stage,created_at,updated_at", ",'NEW',now(),now()"] : ["",""]
      input+=`INSERT INTO ${app}.${table}(owner_id,reference,tenant${extra[0]}) VALUES('${u.id}','${u.id}','private'${extra[1]});`
      input+=session(u,app)
    }
  }
  sql(input+"COMMIT;")
}

function request(app,u,op,target) {
  const host=app+".localhost:9101"
  const headers={host, origin:"http://"+host}
  const login=op==="login"
  const body=login ? u.code[app] : JSON.stringify({op,target})
  headers["content-length"]=Buffer.byteLength(body)
  if (!login) {
    headers.cookie=u.cookie[app]
    headers["content-type"]="application/json"
    // A client header must not override the subject supplied by the Core.
    headers["x-goverun-user"]=people[1].id
  }
  return new Promise((resolve,reject) => {
    const start=performance.now()
    const req=http.request({agent,host:"127.0.0.1",port,path:login?"/.goverun/login":"/",method:"POST",headers,timeout:30000},res=>{
      const chunks=[]
      res.on("data",c=>chunks.push(c)).on("error",reject).on("end",()=>{
        try {
          const status=res.statusCode, trace=res.headers["x-goverun-trace"]
          if(login) {
            assert.equal(status,204)
            u.cookie[app]=res.headers["set-cookie"][0].split(";")[0]
          } else {
            assert.match(trace,/^[a-f0-9-]{36}$/)
            traces.push([trace,u.id,status,app])
          }
          const text=Buffer.concat(chunks).toString()
          resolve({status,trace,data:text.startsWith("{")?JSON.parse(text):{},ms:performance.now()-start})
        } catch(e) { reject(e) }
      })
    })
    req.on("error",reject).on("timeout",()=>req.destroy(Error("Request timed out")))
    req.end(body)
  })
}

async function wave(app,op,after=false) {
  const responses=await Promise.all(people.map((u,i)=>request(app,u,op,["wrong","cross"].includes(op)?people[(i+1)%200].id:undefined)))
  for (const [i,{status,data,trace}] of responses.entries()) {
    const u=people[i]
    const denied=u.group===3 || op==="wrong" || op==="secret" || (["rollback","create"].includes(op) && u.group!==0)
    assert.equal(status,denied?403:op==="rollback"?409:200,`${app} ${op} group ${u.group} HTTP ${status} ${data.code||""}`)
    if (denied || op==="rollback") continue
    if (op==="cross") {
      assert.equal(data.changed,0)
      continue
    }
    const count=op==="unbound" || u.group===2 ? 0 : (u.group===0 && after?2:1)
    assert.deepEqual(data.owners,Array(count).fill(u.id))
    if (op==="create") expectedWrites.add(trace)
    if (op==="unbound") continue
    assert.ok(Number.isInteger(data.pid))
    if (!reused.has(data.pid)) reused.set(data.pid,new Set())
    reused.get(data.pid).add(u.id)
  }
  const times=responses.map(r=>r.ms).sort((a,b)=>a-b)
  console.log(app,op,JSON.stringify({n:200,p50:Math.round(times[99]),p95:Math.round(times[189]),
    denied:responses.filter(r=>r.status===403).length}))
}

async function reconcile() {
  await new Promise(resolve=>setTimeout(resolve,900))
  assert.equal(new Set(traces.map(t=>t[0])).size,traces.length)
  let matched=0, denied=0, writes=0
  for(let offset=0;offset<traces.length;offset+=500) {
    const rows=traces.slice(offset,offset+500).map(([trace,user,status,app])=>
      `('${trace}'::uuid,'${user}'::uuid,${status},'${app}',${expectedWrites.has(trace)})`)
    const totals=sql(`WITH expected(trace,subject,status,app,written) AS (VALUES ${rows.join(",")})
      SELECT count(*),count(*) FILTER(WHERE a.status=403),count(l.id),count(*) FILTER(
        WHERE (e.written AND l.actor_uid=e.subject AND l.new_record->>'owner_id'=e.subject::text AND l.table_schema=e.app)
        OR (NOT e.written AND l.id IS NULL))
      FROM expected e JOIN pooled.http_audit a ON a.trace=e.trace AND a.actor=e.subject
        AND a.source_app=e.app AND a.status=e.status AND a.finished_at IS NOT NULL
        AND a.outcome IN ('complete','rejected')
      LEFT JOIN rootcx_system.audit_log l ON l.trigger_ref=e.trace::text;`).split("|").map(Number)
    assert.equal(totals[0],rows.length,"missing or duplicate HTTP evidence")
    assert.equal(totals[3],rows.length,"unexpected or misattributed change")
    matched+=totals[0];denied+=totals[1];writes+=totals[2]
  }
  assert.equal(writes,expectedWrites.size)
  console.log("audit",JSON.stringify({matched,denied,writes}))
}

async function checkClaims() {
  const lea=people[0], paul=people[1]
  function expense(u){
    return sql(`select id from claims.expenses where reference='${u.id}'`)
  }
  for(const op of ["rebind","foreign","alter"]) {
    assert.equal((await request("claims",lea,op)).status,403,op)
  }
  const spoof=await request("claims",lea,"spoof",paul.id)
  assert.equal(spoof.status,403)
  assert.equal(spoof.data.code,"42501")
  const cross=await request("claims",lea,"link",expense(paul))
  assert.equal(cross.status,409)
  assert.equal(cross.data.code,"23503")
  const own=await request("claims",lea,"link",expense(lea))
  assert.equal(own.status,200)
  expectedWrites.add(own.trace)
  assert.equal(sql("SELECT count(*) FROM claims.receipts"),"1")
  console.log("claims verified rebind, cross-schema, DDL, spoofing and owner-scoped FK")
}

async function evolution(mode) {
  const [enabled,count,changed]=sql("SELECT enabled,(SELECT count(*) FROM claims.expenses),(SELECT count(*) FROM claims.expenses WHERE unpublished IS NOT NULL) FROM rootcx_system.orm_contracts WHERE app_id='claims'").split("|")
  assert.equal(count,"250")
  assert.equal(changed,"0")
  if(mode==="closed") {
    assert.equal(enabled,"f")
    assert.equal(sql("SELECT rolcanlogin FROM pg_roles WHERE rolname='pool_claims'"),"f")
    console.log("closed after refusal, all 250 records retained")
    return
  }
  assert.equal(enabled,"t")
  const u=people[0]
  u.id=sql("SELECT owner_id FROM claims.expenses GROUP BY owner_id HAVING count(*)=2 LIMIT 1")
  sql(session(u,"claims"))
  await request("claims",u,"login")
  const restricted=await request("claims",u,"private")
  assert.equal(restricted.status,403)
  assert.equal(restricted.data.code,"42501")
  const reply=await request("claims",u,"read")
  assert.deepEqual(reply.data.owners,[u.id,u.id])
  console.log(mode,"250 records, development update excluded, new field private")
  await reconcile()
}

async function run(){
  if(process.argv[2]) return evolution(process.argv[2])
  seed()
  for (const app of Object.keys(tables)) {
    await Promise.all(people.map(u=>request(app,u,"login")))
  }
  sql(`UPDATE rootcx_system.rbac_roles SET permissions='{}' WHERE name='${role(3)}'`)
  for (const [app,table] of Object.entries(tables)) {
    reused.clear()
    await wave(app,"read")
    await wave(app,"cross")
    await wave(app,"wrong")
    await wave(app,"unbound")
    await wave(app,"secret")
    await wave(app,"rollback")
    await wave(app,"create",true)
    await wave(app,"read",true)
    assert.equal(sql(`SELECT count(*)||'|'||count(DISTINCT owner_id)||'|'||count(status) FROM ${app}.${table}`),"250|200|0")
    const subjects=[...reused.values()].map(s=>s.size)
    assert.ok(reused.size<=8 && Math.max(...subjects)>1)
    console.log(app,"distinct subjects per PostgreSQL backend",subjects.join(","))
  }
  const editor = people[0]
  const advance = await request("support",editor,"advance")
  assert.equal(advance.status,200)
  assert.equal(advance.data.changed,1)
  expectedWrites.add(advance.trace)
  assert.equal(sql(`SELECT count(*) FROM rootcx_system.audit_log
    WHERE table_schema='support' AND table_name='tickets' AND operation='UPDATE'
    AND trigger_ref='${advance.trace}' AND new_record->>'stage'='ASSIGNED'
    AND (new_record->>'created_at')::timestamptz='2001-01-01 00:00:00Z'
    AND (new_record->>'updated_at')::timestamptz='2001-01-02 00:00:00Z'
    AND changed_at>now()-interval '1 hour'`),"1")
  assert.equal(sql(`SELECT count(*) FROM rootcx_system.audit_log
    WHERE table_schema='support' AND table_name='tickets' AND operation='INSERT'
    AND new_record->>'stage'='NEW' AND (new_record->>'created_at')::timestamptz='2001-01-01 00:00:00Z'
    AND changed_at>now()-interval '1 hour'`),"50")
  sql(`DO $$ BEGIN
    UPDATE support.tickets SET stage='UNKNOWN' WHERE id=(SELECT min(id) FROM support.tickets);
    RAISE EXCEPTION 'missing check';
    EXCEPTION WHEN check_violation THEN NULL;
  END $$;`)
  assert.equal(sql("SELECT has_column_privilege('pool_support','support.tickets','created_at','UPDATE')"),"f")
  console.log("Hibernate status constraint, immutable creation time and independent audit clock verified")
  await checkClaims()
  await reconcile()
}
module.exports = {sql, people, session, request, agent, traces}
if (require.main === module) run().catch(e=>{
  console.error(e.stderr?.slice(-500) || e.stack)
  process.exitCode=1
}).finally(()=>agent.destroy())
