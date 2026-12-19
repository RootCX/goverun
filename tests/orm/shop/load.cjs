// Disposable Compose fixture only. In production identities are provisioned by
// the tenant, outside the app. Exercise the actual operator protocol for Paul.
const assert = require("node:assert/strict")
const {execFileSync} = require("node:child_process")
const {sql, people, session, request, agent, traces} = require("../load.cjs")
const paul = people[41]
const other = people[0]
const writes = new Map()
const cli = (...args) => execFileSync("goverun",args,{encoding:"utf8",stdio:["ignore","pipe","pipe"]})
const access = mode => cli("access","shop",mode,"paul")
const link = (action,customer) => cli(action+"-user","--app","shop","paul",String(customer))
const send = (u,op,target) => request("shop",u,op,target)

function setup() {
  assert.equal(sql("SELECT count(*) FROM shop.users WHERE password='!disabled'"),"200")
  assert.equal(sql(`SELECT count(*) FROM rootcx_system.audit_log
    WHERE table_schema='shop' AND table_name='users' AND operation='INSERT'
    AND NOT (new_record ?| array['password','created_at'])`),"200")
  for (const role of ["pool_shop","rootcx_app_executor","goverun_protected_reader"]) {
    assert.equal(sql(`SELECT has_column_privilege('${role}','shop.users','password','SELECT,INSERT,UPDATE')`),"f")
  }
  console.log("200 import-only values initialized, hidden from runtime roles and redacted in audit")
  assert.equal(sql("SELECT count(*) FROM shop.product_information"),"2")
  access("editor-delete")
  link("link",42)
  paul.id = sql("SELECT id FROM rootcx_system.users WHERE email='paul@shop.test'")
  assert.match(paul.id,/^[a-f0-9-]{36}$/)
  assert.equal(sql(`SELECT customer_id FROM rootcx_system.orm_identities WHERE app_id='shop' AND user_id='${paul.id}'`),"42")
  let seed = `BEGIN;
    INSERT INTO rootcx_system.rbac_roles(name,permissions)
      SELECT 'shop_test_editor',permissions FROM rootcx_system.rbac_roles WHERE name='local:shop:paul';`
  for (const [i,u] of people.entries()) {
    u.customer = i+1
    if (u !== paul) seed += `
      INSERT INTO rootcx_system.users(id,email) VALUES('${u.id}','${u.id}@shop.test');
      INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES('${u.id}','shop_test_editor');
      INSERT INTO rootcx_system.orm_identities(app_id,user_id,customer_id) VALUES('shop','${u.id}',${u.customer});`
    seed += session(u,"shop")
  }
  sql(seed+"COMMIT;")
}

function visible(data, customer, bound=true) {
  assert.equal(data.customer,customer)
  assert.deepEqual(data.products,bound?[1,2]:[])
  for (const table of ["users","cart","orders","wishlist","shipping"])
    assert.deepEqual(data[table],customer?[customer]:[],table)
  assert.deepEqual(data.statuses,customer?["PLACED"]:[])
  assert.deepEqual(data.names,customer?["Customer "+customer]:[])
  assert.equal(data.orderIds.length,customer?1:0)
  assert.deepEqual(data.items,data.orderIds)
}

async function wave(op) {
  const results = await Promise.all(people.map((u,i)=>send(u,op,people[(i+1)%people.length].customer)))
  const backends = new Set()
  for (const [i,{status,data,trace}] of results.entries()) {
    const u = people[i]
    assert.equal(status,op==="wrong"?403:200,`shop ${op} customer ${u.customer} returned ${status} ${data.code||""}`)
    if (op==="wrong") assert.equal(data.code,"42501")
    else if (op==="cross") assert.equal(data.changed,0)
    else {
      visible(data,op==="unbound"?null:u.customer,op!=="unbound")
      assert.ok(Number.isInteger(data.pid))
      backends.add(data.pid)
      if (op==="create") {
        writes.set(trace,5)
        u.order = data.orderIds[0]
      }
      if (op==="read") assert.equal(data.orderIds[0],u.order)
    }
  }
  if (backends.size) assert.ok(backends.size<=8,"shared PostgreSQL pool")
  const times = results.map(r=>r.ms).sort((a,b)=>a-b)
  console.log("shop",op,JSON.stringify({n:results.length,p95:Math.round(times[189]),backends:backends.size}))
}

async function revoke() {
  for (const [op,target] of [["rebind"],["secret"],["spoof",other.id],["catalog"],["link",other.order]]) {
    const {status,data}=await send(paul,op,target)
    assert.equal(status,403,op)
    assert.equal(data.code,"42501",op)
  }
  assert.equal((await send(paul,"rollback")).status,409)
  assert.throws(()=>link("unlink",1),/409/)
  visible((await send(paul,"read")).data,42)
  link("unlink",42)
  visible((await send(paul,"read")).data,null)
  assert.equal((await send(paul,"wrong",42)).status,403)
  assert.throws(()=>link("link",1),/409/)
  link("link",42)
  access("viewer")
  visible((await send(paul,"read")).data,42)
  assert.equal((await send(paul,"create")).status,403)
  access("editor")
  assert.equal((await send(paul,"delete")).data.changed,0)
  access("editor-delete")
  const removed = await send(paul,"delete")
  assert.equal(removed.data.changed,1)
  writes.set(removed.trace,1)
  access("none")
  assert.equal((await send(paul,"read")).status,403)
  visible((await send(other,"read")).data,1)
  assert.equal(sql("SELECT count(*) FROM shop.cart"),"199")
  assert.equal(sql("SELECT count(DISTINCT customer_id) FROM shop.orders"),"200")
  assert.equal(sql("SELECT count(*) FROM shop.order_item"),"200")
}

function reconcile() {
  assert.equal(new Set(traces.map(t=>t[0])).size,traces.length)
  const customer = new Map(people.map(u=>[u.id,u.customer]))
  for(let offset=0;offset<traces.length;offset+=500) {
    const expected = traces.slice(offset,offset+500).map(([trace,user,status])=>
      `('${trace}'::uuid,'${user}'::uuid,${status},${customer.get(user)},${writes.get(trace)||0})`)
    const count = sql(`WITH expected(trace,subject,status,customer,effects) AS (VALUES ${expected.join(",")})
      SELECT count(*) FROM (
        SELECT e.trace FROM expected e
        JOIN pooled.http_audit a ON a.trace=e.trace AND a.actor=e.subject
          AND a.source_app='shop' AND a.status=e.status AND a.finished_at IS NOT NULL
        LEFT JOIN rootcx_system.governance_evidence w ON w.trace=e.trace AND w.kind='write'
        LEFT JOIN rootcx_system.audit_log l ON l.id=(w.details->>'audit_id')::bigint
          AND l.trigger_ref=e.trace::text AND l.actor_uid=e.subject AND l.table_schema='shop'
        GROUP BY e.trace,e.effects HAVING count(w.id)=e.effects AND count(l.id) FILTER (
          WHERE w.actor=e.subject AND w.authority->>'customer_id'=e.customer::text AND w.plan IS NOT NULL
        )=e.effects) checked`)
    assert.equal(Number(count),expected.length,"shop HTTP and committed row evidence")
  }
  console.log("shop verified shared catalog, 200 private customers, parent scope, revocation and audit", {requests:traces.length,writes:1001})
}

async function run() {
  setup()
  await Promise.all(people.map(u=>send(u,"login")))
  for (const op of ["create","read","cross","wrong","unbound"]) await wave(op)
  await revoke()
  await new Promise(resolve=>setTimeout(resolve,900))
  reconcile()
}
run().catch(e=>{
  console.error(e.stderr?.slice(-500) || e.stack)
  process.exitCode=1
}).finally(()=>agent.destroy())
