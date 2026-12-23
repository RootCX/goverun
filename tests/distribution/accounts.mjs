import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import { createHmac, randomBytes } from 'node:crypto'
import { request } from 'node:http'
import { existsSync, statSync, readFileSync } from 'node:fs'

const {GOVERUN_PROJECT:project,GOVERUN_HOME:home,GOVERUN_CORE_PORT:port,GOVERUN_WEB_PORT:web} = process.env
assert.match(project,/^gvnative[a-f0-9]{8}$/)
assert.ok(home && port && web && !process.env.GOVERUN_TEST_FIXTURES)
const server='http://127.0.0.1:'+port
const member={GOVERUN_HOME:home+'-member',GOVERUN_SERVER:server}
function cli(args,input,env={},fail=false) {
  const p=spawnSync('goverun',args.split(' '),{env:{...process.env,...env},input:input ? JSON.stringify(input) : '',encoding:'utf8',timeout:150000})
  if (p.status!==(fail ? 1 : 0)) throw new Error(args+' exit '+p.status+' '+p.stderr.replace(/[\w.-]{32,}/g,'…').slice(-650))
  return fail ? p.stderr : p.stdout.trim()
}
const staff=(args,input,fail)=>cli(args,input,member,fail)
function code(seed,offset=0) {
  const bytes=Buffer.alloc(8)
  bytes.writeBigUInt64BE(BigInt(Math.floor(Date.now()/30000)+offset))
  const mac=createHmac('sha1',Buffer.from(seed,'hex')).update(bytes).digest()
  return String((mac.readUInt32BE(mac[19]&15)&0x7fffffff)%1000000).padStart(6,'0')
}
function enroll(email) {
  const seed=randomBytes(20).toString('hex')
  return {email,password:randomBytes(4).toString('hex'),seed,code:code(seed)}
}
const email='member@example.org', admin='admin@example.org'
const initial={...enroll(admin),organization:'CI'}
const setup=JSON.parse(cli('up --stdin',initial).split('\n').at(-1))
assert.ok(setup.recovery && !existsSync(home+'/.goverun/bootstrap.key'))
assert.equal(statSync(setup.session).mode&0o777,0o600)
const session=JSON.parse(cli('whoami --json'))
assert.equal(session.email,admin)
assert.equal(session.canDeployLocally,true)
assert.equal(JSON.parse(cli('users --json')).users.length,1)
cli('login portal member',null,{},true)
cli('setup --stdin',{...initial,token:randomBytes(32).toString('base64url')},{},true)
const cancelled=JSON.parse(cli('users invite '+email+' --json')).invitation
cli('users cancel '+email)
staff('activate --stdin',{...enroll(email),token:cancelled},true)
const token=JSON.parse(cli('users invite '+email+' --json')).invitation
assert.ok(token)
const account={...enroll(email),token}
assert.match(staff('activate --stdin',{...account,password:account.password.slice(1)},true),/HTTP 400/)
assert.match(staff('activate --stdin',{...account,code:'invalid'},true),/HTTP 401/)
const activation=JSON.parse(staff('activate --stdin',account))
assert.ok(activation.recovery)
staff('activate --stdin',account,true)
staff('users audit',null,true)
assert.match(staff('users',null,true),/403/)
assert.match(staff('users invite other@example.org',null,true),/403/)
const login={email,password:account.password,code:code(account.seed,1)}
staff('login --stdin',{...login,code:'invalid'},true)
staff('login --stdin',login)
staff('login --stdin',login,true)
assert.equal(JSON.parse(staff('whoami --json')).email,email)
assert.equal(JSON.parse(staff('whoami --json')).canDeployLocally,false)
console.log('PASS administrator, invitation, activation, mandatory MFA, replay and admin boundary')
if (process.env.GOVERUN_TEST_NO_WEB==='1') {
  cli('users disable '+email)
  staff('whoami',null,true)
  cli('users enable '+email)
  staff('whoami',null,true)
  cli('logout')
  cli('whoami',null,{},true)
  console.log('PASS disable, reactivation without restoring sessions and logout without a web domain')
  process.exit(0)
}
assert.match(cli('create starter'), /Created /)
assert.equal(JSON.parse(readFileSync('starter/manifest.json')).appId,'starter')
assert.match(cli('check portal'), /Startup checked/)
cli('deploy portal')
cli('ps')
cli('describe portal')
staff('login portal',null,true)
staff('access portal viewer '+email,null,true)
cli('access --server '+server+' portal viewer '+email)
cli('access portal --user '+email)
const link=new URL(staff('login portal'))
assert.equal(link.origin,'http://portal.localhost:'+web)
function visit(cookie,source=link,path='/',method='GET') {
  const link=source
  const ticket=link.hash.slice(1)
  return new Promise((resolve,reject)=>{
    const headers={host:link.host,origin:link.origin}
    if (cookie) headers.cookie=cookie
    else headers['content-length']=ticket.length
    const req=request({agent:false,hostname:'127.0.0.1',port:web,path:cookie ? path : link.pathname,method:cookie?method:'POST',headers},res=>{
      let body=''
      res.on('data',data=>{body+=data})
      res.on('end',()=>resolve({status:res.statusCode,cookie:res.headers['set-cookie']?.[0]?.split(';')[0],body}))
    })
    req.on('error',error=>reject(new Error(link.hostname+' '+method+' '+path+' '+error.message)))
    req.end(cookie?undefined:ticket)
  })
}
const opened=await visit()
assert.equal(opened.status,204)
assert.ok(opened.cookie)
assert.notEqual((await visit()).status,204)
assert.equal(JSON.parse((await visit(opened.cookie)).body).email,email)
// A native web session must not outlive the session that issued it.
const counts=execFileSync('docker',['exec','-i',project+'-postgres-1','sh','-ec',
  'PGPASSWORD="$POSTGRES_PASSWORD" exec psql -h postgres -XqAt -U goverun -d goverun -v ON_ERROR_STOP=1'],{
  encoding:'utf8',input:`BEGIN;
    SELECT count(*) FROM pooled.web_sessions;
    DELETE FROM rootcx_system.sessions WHERE user_id=(SELECT id FROM rootcx_system.users WHERE email='member@example.org');
    SELECT count(*) FROM pooled.web_sessions;
    ROLLBACK;`
})
assert.equal(counts.trim(),'1\n0')
cli('access portal editor '+email)
cli('access portal none '+email)
assert.ok([401,403].includes((await visit(opened.cookie)).status))
staff('login portal',null,true)
assert.ok(JSON.parse(cli('audit portal --denied --json')).length)
const changes=JSON.parse(cli('audit portal --user '+email+' --json'))
assert.ok(changes.some(e=>e.kind==='account' && e.email===admin && e.details.operation==='none'),'missing revocation evidence')
console.log('PASS authenticated deploy, real web session, ticket replay, live revoke and audit')
cli('deploy probe')
const connector = home+'/.goverun/probe/password'
assert.equal(statSync(connector).mode & 0o777, 0o600)
assert.equal(statSync(home+'/.goverun/probe/app.yaml').mode & 0o777, 0o600)
const previous = readFileSync(connector,'utf8').trim()
assert.ok(/^[0-9a-f]{64}$/.test(previous))
cli('deploy probe')
assert.ok(readFileSync(connector,'utf8').trim() !== previous)
console.log('PASS deployment with PostgreSQL contract and private connector rotation')
cli('access probe viewer '+email)
cli('access probe editor-delete '+email,null,{},true)
const probe=new URL(staff('login probe'))
const browser=(await visit(null,probe)).cookie
const tasks=method=>visit(browser,probe,'/tasks',method)
assert.equal((await tasks('POST')).status,403)
cli('access probe editor '+email)
const write=await tasks('POST')
assert.equal(write.status,200)
assert.equal(JSON.parse(write.body).owners.length,1)
cli('access probe viewer '+email)
assert.equal((await tasks('POST')).status,403)
const writes=JSON.parse(cli('audit probe --changes --user '+email+' --json'))
assert.ok(writes.some(e=>e.email===email && e.details.table==='tasks'))
console.log('PASS SQLAlchemy, live viewer/editor switch, PostgreSQL denials and write evidence')
cli('roles revoke admin '+admin,null,{},true)
cli('roles create reviewers app:portal:invoke')
cli('roles assign reviewers '+email)
staff('login portal')
cli('access portal none '+email,null,{},true)
cli('roles revoke reviewers '+email)
staff('login portal',null,true)
cli('roles')
cli('users disable '+email)
staff('whoami',null,true)
assert.ok([401,403].includes((await tasks('GET')).status))
cli('users enable '+email)
staff('whoami',null,true)
const reset={...enroll(email),recovery:activation.recovery,currentPassword:account.password}
const rotated=JSON.parse(staff('recover --stdin --lost-authenticator',reset))
assert.ok(rotated.recovery && rotated.recovery!==reset.recovery)
staff('recover --stdin --lost-authenticator',{...reset,...enroll(email),currentPassword:reset.password},true)
staff('logout')
staff('whoami',null,true)
staff('login --stdin',{email,password:reset.password,code:code(reset.seed,1)})
await new Promise(resolve=>setTimeout(resolve,31000-Date.now()%30000))
const finalIdentity=enroll(email)
const changed=JSON.parse(staff('recover --stdin',{...finalIdentity,recovery:rotated.recovery,currentCode:code(reset.seed,1)}))
assert.ok(changed.recovery)
const activity=JSON.parse(cli('users audit --json'))
for (const action of ['invite','activate','disable','recover','access','logout'])
  assert.ok(activity.some(e=>e.action===action && e.account===email && e.allowed),action)
assert.ok(activity.some(e=>e.action==='login' && e.account===email && !e.allowed && !e.actor))
for (const secret of [activation.recovery,account.password,account.seed,token])
  assert.ok(!JSON.stringify(activity).includes(secret))
async function verifyScale() {
  const credential=readFileSync(setup.session,'utf8')
  async function api(path,body,token=credential,expected=200) {
    const response=await fetch(server+'/api/v1/'+path,{
      method:body?'POST':'GET',headers:{...(token?{authorization:'Bearer '+token}:{}),'content-type':'application/json'},
      body:body && JSON.stringify(body),redirect:'error'
    })
    assert.equal(response.status,expected,path)
    if (expected===200) return response.json()
    await response.body?.cancel()
  }
  const people=Array.from({length:200},(_,i)=>({
    email:'employee'+i+'@example.org',role:['editor','viewer','editor','none'][i%4]
  }))
  const queue=[...people]
  // Leave one Argon2 slot free for concurrent interactive users.
  await Promise.all(Array.from({length:3},async()=>{
    while(queue.length) {
      const person=queue.shift(), {email,role}=person
      const {invitation}=await api('accounts/invite',{email})
      const {accessToken}=await api('auth/native/activate',{...enroll(email),token:invitation},null)
      if(role==='none') {
        await api('apps/probe/web-session',{},accessToken,403)
        continue
      }
      await api('console/apps/probe/grants',{email,role})
      const {url}=await api('apps/probe/web-session',{},accessToken)
      person.source=new URL(url)
      assert.equal(person.source.origin,'http://probe.localhost:'+web)
      const session=await visit(null,person.source)
      assert.equal(session.status,204)
      assert.ok(session.cookie)
      person.cookie=session.cookie
    }
  }))
  const {users}=await api('accounts')
  const ids=new Map(users.filter(u=>u.mfa).map(u=>[u.email,u.id]))
  assert.ok(people.every(p=>ids.has(p.email)))
  const active=people.filter(p=>p.cookie)
  assert.equal(active.length,150)
  for(const method of ['POST','GET']) {
    await Promise.all(active.map(async({source,cookie,email,role})=>{
      const response=await visit(cookie,source,'/tasks',method)
      if(role==='viewer' && method==='POST') return assert.equal(response.status,403)
      assert.equal(response.status,200)
      assert.deepEqual(JSON.parse(response.body).owners,role==='editor'?[ids.get(email)]:[])
    }))
  }
  console.log('PASS 200 MFA accounts · 100 isolated writes · 50 read-only · 50 refused app access')
}
if (process.env.GOVERUN_TEST_SCALE==='1') await verifyScale()

cli('stop')
cli('up')
assert.equal(JSON.parse(cli('users --json')).users.length,process.env.GOVERUN_TEST_SCALE==='1'?202:2)
assert.equal(JSON.parse(staff('whoami --json')).email,email)
console.log('PASS roles, disable, two recovery paths, rotation, logout and persistence')
for (let i=0;i<5;i++) staff('login --stdin',{email,password:finalIdentity.password,code:'00000x'},true)
staff('login --stdin',{email,password:finalIdentity.password,code:code(finalIdentity.seed,1)},true)
const failures=JSON.parse(cli('users audit --json')).filter(e=>e.account===email && e.action==='login' && !e.allowed)
assert.ok(failures.length>=5)
console.log('PASS five failed logins block valid credentials and leave evidence')

cli('down')
assert.ok(existsSync(home+'/.goverun/accounts.json'))
cli('down --volumes --yes')
for (const name of ['accounts.json','networks.json','start.log','portal','probe'])
  assert.ok(!existsSync(home+'/.goverun/'+name))
assert.ok(existsSync('portal/server.mjs') && existsSync('probe/server.py'))
console.log('PASS reset after down removes deployed apps and keeps source code')
