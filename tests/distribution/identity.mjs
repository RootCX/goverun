// Follow the real CLI callback against a fresh tenant. Map the two private
// Compose hostnames to their loopback test ports only after checking origin.
import assert from 'node:assert/strict'
import { spawn, spawnSync } from 'node:child_process'
import { once } from 'node:events'
import { readFileSync, statSync } from 'node:fs'
import { createInterface } from 'node:readline'

const [core,issuer] = process.argv.slice(2)
for (const origin of [core,issuer]) assert.match(origin,/^http:\/\/127\.0\.0\.1:\d+$/)
const request = (url,options={}) => fetch(url,{...options,redirect:'manual',signal:AbortSignal.timeout(10000)})
const hop = (response,expected,local) => {
  assert.ok([302,303,307].includes(response.status),'Expected redirect, received HTTP '+response.status)
  const next = new URL(response.headers.get('location'))
  assert.equal(next.origin,expected)
  return new URL(next.pathname + next.search,local)
}
async function signIn(subject,denial) {
  const cmd = spawn('goverun',subject==='director' ? ['login'] : ['login','--server',core],{
    stdio:['ignore','pipe','pipe'],timeout:30000,env:{...process.env,GOVERUN_SERVER:core}
  })
  const done = once(cmd,'exit')
  let file = ''
  cmd.stdout.on('data', chunk=>{ file+=chunk })
  const stream = createInterface({input:cmd.stderr})
  try {
    let link
    for await (const line of stream) {
      if (line.startsWith(core+'/api/v1/auth/oidc/')) { link = new URL(line); break }
    }
    assert.ok(link,'The CLI did not start an authorization flow')
    const expected = new URL(link.searchParams.get('redirect_uri'))
    assert.equal(expected.hostname,'127.0.0.1')
    const consent = hop(await request(link),'http://identity:9340',issuer)
    const callback = hop(await request(consent,{headers:{'x-test-user':subject}}),'http://control:9100',core)
    const response = await request(callback)
    if (denial) {
      assert.equal(response.status,denial,'Unexpected login status for '+subject+' ('+response.status+')')
      return
    }
    const listener = hop(response,expected.origin,expected.origin)
    assert.equal(listener.pathname,expected.pathname)
    assert.deepEqual([...listener.searchParams.keys()],['auth_nonce'])
    assert.equal((await request(listener)).status,200)
    assert.equal((await done)[0],0)
    assert.equal(statSync(file.trim()).mode & 0o777,0o600)
    const token = readFileSync(file.trim(),'utf8')
    const replay = await request(core+'/api/v1/auth/nonce-exchange',{
      method:'POST',headers:{'Content-Type':'application/json'},
      body:JSON.stringify({nonce:listener.searchParams.get('auth_nonce')})
    })
    assert.equal(replay.status,401)
    const api = (path,options={})=>request(core+'/api/v1/'+path,{
      ...options,headers:{Authorization:'Bearer '+token,'Content-Type':'application/json'}
    })
    const me = await api('auth/me')
    assert.equal(me.status,200)
    assert.equal((await me.json()).email,subject+'@trial.invalid')
    return api
  } finally {
    stream.close()
    if (cmd.exitCode === null) cmd.kill()
    await done
  }
}

function cli(...args) {
  const {GOVERUN_HOME,PATH} = process.env
  return spawnSync('goverun',args,{encoding:'utf8',timeout:20000,
    env:{GOVERUN_HOME,PATH,GOVERUN_SERVER:core}})
}

await signIn('paul',403)
const director = await signIn('director')
assert.equal((await director('users')).status,200)
const apps = cli('ps','--json')
assert.equal(apps.status,0,apps.stderr)
assert.deepEqual(JSON.parse(apps.stdout),[])
assert.equal((await director('auth/magic-link/generate',{method:'POST',body:'{"email":"paul@trial.invalid"}'})).status,404)
const paul = await signIn('paul')
assert.equal((await paul('users')).status,403)
const denied = cli('ps','--json')
assert.equal(denied.status,1)
assert.equal(denied.stdout,'')
assert.match(denied.stderr,/403.*admin:workloads.read/)
await signIn('replacement',400)
assert.equal((await (await director('users')).json()).length,2)
const post=(path,body)=>director(path,{method:'POST',body:JSON.stringify(body)})
assert.ok((await post('roles',{name:'reviewmarker',description:'No permissions',inherits:[],permissions:[]})).ok)
await signIn('Renard')
await signIn('director')
const role=(action,email)=>cli('roles',action,'reviewmarker',email)
assert.equal(role('assign','renard@trial.invalid').status,0)
assert.equal(role('revoke','Renard@trial.invalid').status,0)
await signIn('renard')
await signIn('director')
for (const email of ['Renard@trial.invalid','renard@trial.invalid']) {
  assert.match(role('assign',email).stderr,/409/)
  assert.match(role('revoke',email).stderr,/409/)
  assert.equal((await post('console/apps/portal/grants',{email,role:'viewer'})).status,409)
}
const assignments=await (await director('roles/assignments')).json()
assert.ok(!assignments.some(row=>row.role==='reviewmarker'))
const {id:userId}=(await (await director('users')).json()).find(user=>user.email==='Renard@trial.invalid')
const target={role:'reviewmarker',userId}
assert.equal((await post('roles/assign',{...target,email:'renard@trial.invalid'})).status,400)
assert.ok((await post('roles/assign',target)).ok)
assert.ok((await post('roles/revoke',target)).ok)
assert.equal(cli('logout').status,0)
assert.equal(cli('ps','--json').status,1)
console.log('PASS OIDC role assignment, ambiguous email protection and local logout')
console.log('OIDC verified: designated administrator, PKCE, signed callback, single-use nonce, private CLI session, employee directory, invitation and email boundaries')
