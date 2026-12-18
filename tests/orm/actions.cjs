// End-to-end protected reads and allowlisted HTTPS transfers with a private CA.
const assert=require("node:assert/strict")
const fs=require("node:fs")
const {randomUUID}=require("node:crypto")
const {execFileSync}=require("node:child_process")
const {sql,session,agent,request}=require("./load.cjs")

const app="shop"
const host=app+".localhost:9101"
const actor={id:sql("SELECT user_id FROM rootcx_system.orm_identities WHERE app_id='shop' AND customer_id=1"),code:{},cookie:{}}
const plan=sql("SELECT plan FROM rootcx_system.orm_revisions r JOIN rootcx_system.orm_contracts c ON c.revision=r.id WHERE c.app_id='shop'")
assert.match(plan,/^[a-f0-9]{64}$/)
const file=process.env.TEST_ACTIONS+"/actions.json"
const record={app,name:"statement",plan,table:"statements",fields:["balance"],destination:{type:"read"}}
const endpoint=path=>({...record,name:path==="send"?"finance":path,destination:{type:"https",url:"https://recipient/"+path}})
const save=(...actions)=>{
  fs.writeFileSync(file+".new",JSON.stringify(actions))
  fs.chmodSync(file+".new",0o644)
  fs.renameSync(file+".new",file)
}
const core="http://127.0.0.1:"+Number(process.env.TEST_CORE_PORT)+"/api/v1"
let token
const call=async(name,body={},headers={})=>{
  const response=await fetch(core+"/apps/shop/actions/"+name,{
    method:"POST",headers:{"content-type":"application/json",authorization:"Bearer "+token,...headers},
    body:JSON.stringify({recordId:"1",requestId:randomUUID(),...body})
  })
  return {status:response.status,text:await response.text(),trace:response.headers.get("x-rootcx-trace")}
}
async function run(){
  sql(session(actor,app))
  await request(app,actor,"login")
  assert.equal((await request(app,actor,"statement")).status,403)
  const secret=require("node:crypto").randomBytes(32).toString("base64url")
  const digest=require("node:crypto").createHash("sha256").update(secret).digest("hex")
  sql(`INSERT INTO rootcx_system.magic_link_tokens(token_hash,email,roles,created_by,expires_at)
      SELECT decode('${digest}','hex'),email,ARRAY['shop_test_editor'],'00000000-0000-0000-0000-000000000001',now()+interval '1 minute'
        FROM rootcx_system.users WHERE id='${actor.id}'`)
  const auth=await fetch(core+"/auth/magic-link/consume",{method:"POST",
    headers:{"content-type":"application/json"},body:JSON.stringify({token:secret})})
  assert.equal(auth.status,200)
  token=(await auth.json()).accessToken
  assert.ok(token)
  const cli=(...args)=>execFileSync("goverun",[...args,"--server",new URL(core).origin],
    {encoding:"utf8",stdio:["ignore","pipe","pipe"],env:{...process.env,GOVERUN_TOKEN:token}})
  const privateLink=new URL(cli("login","shop").trim())
  assert.equal(privateLink.host,host)
  assert.equal(privateLink.hash.length,44)
  assert.throws(()=>cli("audit","--app","shop"),/403/)
  assert.equal((await call("statement",{},{authorization:"",cookie:actor.cookie.shop})).status,401)
  assert.ok([403,400].includes((await call("statement",{},{origin:"http://"+host})).status))
  save(record, {...record,name:"stale",plan:"b".repeat(64)}, {...record,name:"hidden",fields:["id"]},
       endpoint("send"),endpoint("redirect"),endpoint("drop"))
  assert.equal((await call("statement")).status,403)
  sql(`INSERT INTO rootcx_system.rbac_roles(name,permissions) VALUES('shop_actions',
    ARRAY['app:shop:action:statement','app:shop:action:finance','app:shop:statements.read.own',
           'app:shop:action:redirect','app:shop:action:drop','app:shop:action:stale','app:shop:action:hidden']);
    INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES('${actor.id}','shop_actions')`)
  assert.equal((await request(app,actor,"statement")).status,403)
  const read=await call("statement")
  assert.equal(read.status,200,read.text)
  assert.deepEqual(JSON.parse(read.text),{balance:17})
  const cliRead=cli("action","statement","--app","shop","--record","1","--request-id",randomUUID())
  assert.deepEqual(JSON.parse(cliRead),{balance:17})
  assert.equal((await call("statement",{recordId:"42"})).status,403)
  assert.equal((await call("statement",{recordId:randomUUID()})).status,403)
  assert.equal((await call("statement",{fields:["password"]})).status,400)
  assert.equal((await call("stale")).status,403)
  assert.equal((await call("hidden")).status,403)
  assert.equal((await call("finance",{recordId:"42"})).status,403)
  assert.equal((await call("finance",{url:"https://recipient/injected"})).status,400)
  const requestId=randomUUID()
  const send=await call("finance",{requestId})
  assert.equal(send.status,200,send.text)
  assert.deepEqual(JSON.parse(send.text),{accepted:true,trace:send.trace})
  assert.equal((await call("finance",{requestId})).status,409)
  const redirect=await call("redirect")
  assert.equal(redirect.status,502)
  const drop=await call("drop")
  assert.equal(drop.status,502)
  const evidence=trace=>sql(`SELECT action FROM rootcx_system.governance_evidence WHERE trace='${trace}'
    AND actor='${actor.id}' AND plan='${plan}' AND details->>'record_id'='1'
    AND details->'fields'='["balance"]'::jsonb AND details ? 'sha256' ORDER BY id`)
  assert.equal(evidence(read.trace),"record.read")
  assert.equal(evidence(send.trace),"transfer.authorized\ntransfer.accepted")
  assert.equal(evidence(redirect.trace),"transfer.authorized\ntransfer.rejected")
  assert.equal(evidence(drop.trace),"transfer.authorized\ntransfer.unknown")
  const log=execFileSync("docker",["logs",process.env.COMPOSE_PROJECT_NAME+"-recipient"],{encoding:"utf8"})
  assert.deepEqual(log.trim().split("\n").map(line=>JSON.parse(line)),[
    ["/send",send.trace,{balance:17}],["/redirect",redirect.trace,{balance:17}],["/drop",drop.trace,{balance:17}]])
  sql(`DELETE FROM rootcx_system.rbac_assignments WHERE user_id='${actor.id}' AND role='shop_actions'`)
  assert.equal((await call("finance")).status,403)
  sql(`INSERT INTO rootcx_system.rbac_roles(name,permissions) VALUES('shop_auditor',ARRAY['admin:audit.read']);
    INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES('${actor.id}','shop_auditor')`)
  const events=JSON.parse(cli("audit","--app","shop","--trace",send.trace))
  assert.deepEqual(events.filter(e=>e.action.startsWith("transfer.")).map(e=>[e.action,e.details.request_id]),
    [["transfer.authorized",requestId],["transfer.accepted",requestId]])
  const receipt=events.find(e=>e.action==="transfer.accepted").details
  assert.deepEqual(receipt.fields,["balance"])
  assert.match(receipt.sha256,/^[a-f0-9]{64}$/)
  assert(!JSON.stringify(events).includes('"balance":17'))
  console.log("Actions verified protected read, scope, field projection, plan mismatch, TLS, duplicate, redirect, lost reply, revocation and receipts")
}
run().catch(e=>{console.error(e.stack);process.exitCode=1}).finally(()=>agent.destroy())
