// Run only in the disposable installation created by tests/distribution/accounts.sh.
const { chromium } = require('playwright-core')
const { spawn, spawnSync } = require('node:child_process')
const { randomBytes, createHmac } = require('node:crypto')
const { once } = require('node:events')
const assert = require('node:assert/strict')
const { setTimeout: sleep } = require('node:timers/promises')
const { GOVERUN_PROJECT:project,GOVERUN_HOME:home,GOVERUN_CORE_PORT:port } = process.env
assert.match(project,/^gvnative[a-f0-9]{8}$/)
assert.ok(home && port && !process.env.GOVERUN_TEST_FIXTURES)
const server='http://127.0.0.1:'+port
const origin='http://localhost:'+port
const base=server+'/api/v1/auth/native/'
const member={GOVERUN_HOME:home+'-employee',GOVERUN_SERVER:server}
const admin='admin@example.org', email='employee@example.org'
function cli(args,env={},input,fail=false) {
  const cmd=spawnSync('goverun',args.split(' '),{env:{...process.env,...env},input:input && JSON.stringify(input),encoding:'utf8',timeout:150000})
  assert.equal(cmd.status,fail?1:0,args+' returned '+cmd.status)
  return fail ? cmd.stderr : cmd.stdout.trim()
}
async function device(browser) {
  const page=await browser.newPage()
  const cdp=await page.context().newCDPSession(page)
  await cdp.send('WebAuthn.enable')
  const {authenticatorId}=await cdp.send('WebAuthn.addVirtualAuthenticator',{options:{
    protocol:'ctap2',transport:'internal',hasResidentKey:true,hasUserVerification:true,isUserVerified:true,automaticPresenceSimulation:true
  }})
  return {page,cdp,authenticatorId}
}
async function interactive(args,devices,answers=[],env={},fail=false) {
  // A real terminal is required to exercise hidden input and bootstrap.
  const child=spawn('python3',['-c','import os,pty,sys;sys.exit(os.waitstatus_to_exitcode(pty.spawn(sys.argv[1:])))','goverun',...args.split(' '),...(args.startsWith('down')?[]:['--no-browser'])],
    {env:{...process.env,...env,TERM:'dumb'},stdio:['pipe','pipe','pipe']})
  let output='',exit
  child.stdout.on('data',data=>{output+=data})
  child.stderr.on('data',data=>{output+=data})
  const done=once(child,'close').then(([code])=>{exit=code})
  async function until(pattern,timeout=15000){
    const limit=Date.now()+timeout
    for(;;){
      const found=output.match(pattern)
      if(found){output=output.slice(found.index+found[0].length); return found}
      if(exit!==undefined || Date.now()>limit) throw new Error(args+' missing '+pattern+' exit '+exit+' · '+output.slice(-220).replace(/[\w-]{25,}/g,'…'))
      await sleep(30)
    }
  }
  try{
    for(const answer of answers){
      await until(/\? [^\r\n]+: /,args==='up'?150000:15000)
      child.stdin.write(answer+'\r')
    }
    for(const {page} of devices){
      const link=(await until(/http:\/\/localhost:\d+\/api\/v1\/auth\/native\/passkey#[\w-]+\.\d+\.[\w-]+/))[0]
      assert.equal(new URL(link).origin,origin)
      await page.goto(link)
      await page.locator('#go').waitFor({timeout:5000})
      await page.locator('#go').click()
      await page.waitForURL(u=>u.hostname==='127.0.0.1',{timeout:8000})
      assert.equal(await page.locator('h1').innerText(),fail?'Could not complete the request':devices.at(-1).page===page?'You’re signed in':'Identity verified')
    }
    await done
    assert.equal(exit,fail?1:0,args+' '+output.slice(-160).replace(/[\w-]{25,}/g,'…'))
  } finally {if(exit===undefined) child.kill()}
}
function code(seed,offset=0) {
  const bytes=Buffer.alloc(8)
  bytes.writeBigUInt64BE(BigInt(Math.floor(Date.now()/30000)+offset))
  const mac=createHmac('sha1',Buffer.from(seed,'hex')).update(bytes).digest()
  return String((mac.readUInt32BE(mac[19]&15)&0x7fffffff)%1000000).padStart(6,'0')
}
async function post(route,body,from) {
  return fetch(base+route,{method:'POST',headers:{'content-type':'application/json',...(from?{origin:from}:{})},body:JSON.stringify(body)})
}
async function rejectReplay(credential) {
  const request={action:'authenticate',purpose:'login'}
  const {ticket,verifier}=await (await post('passkey/start',request)).json()
  const untrusted='http://store.localhost:'+port
  assert.equal((await post('passkey/options',{ticket},untrusted)).status,401)
  const {publicKey}=await (await post('passkey/options',{ticket},origin)).json()
  assert.equal(publicKey.userVerification,'required')
  assert.equal((await post('passkey/complete',{ticket,credential},untrusted)).status,401)
  const {code}=await (await post('passkey/complete',{ticket,credential},origin)).json()
  assert.ok(code)
  assert.equal((await post('passkey/complete',{ticket,credential},origin)).status,401)
  assert.equal((await post('passkey/finish',{code,verifier:ticket})).status,401)
  assert.equal((await post('passkey/finish',{code,verifier},origin)).status,401)
  // The recorded assertion belongs to a different, already consumed challenge.
  assert.equal((await post('passkey/finish',{code,verifier})).status,401)
  assert.equal((await post('passkey/finish',{code,verifier})).status,401)
}

async function main(){
  const browser=await chromium.launch()
  try {
    const owner=await device(browser)
    await interactive('up',[owner],['Finance',admin])
    assert.equal(JSON.parse(cli('whoami --json')).email,admin)
    const keys=await owner.cdp.send('WebAuthn.getCredentials',{authenticatorId:owner.authenticatorId})
    assert.equal(keys.credentials[0].rpId,'localhost')
    assert.ok(keys.credentials[0].isResidentCredential)
    cli('logout')
    const sent=owner.page.waitForRequest(r=>r.url().endsWith('/passkey/complete'))
    await interactive('login',[owner])
    assert.equal(JSON.parse(cli('whoami --json')).email,admin)
    console.log('PASS administrator bootstrap, discoverable WebAuthn login and logout')
    await rejectReplay((await sent).postDataJSON().credential)
    for (const override of [{isBadUV:true},{isBogusSignature:true}]) {
      await owner.cdp.send('WebAuthn.setResponseOverrideBits',{authenticatorId:owner.authenticatorId,...override})
      await interactive('login',[owner],[],{},true)
    }
    await owner.cdp.send('WebAuthn.setResponseOverrideBits',{authenticatorId:owner.authenticatorId})
    console.log('PASS cross-origin requests, replay, unverified user and invalid signature blocked')
    const backup=await device(browser)
    await interactive('passkey add',[owner,backup])
    cli('logout')
    await interactive('login',[backup])
    assert.equal(JSON.parse(cli('whoami --json')).email,admin)
    console.log('PASS additional passkey after reauthentication')
    const staff=await device(browser)
    const invite=JSON.parse(cli('users invite '+email+' --json')).invitation
    await interactive('activate',[staff],[email,invite],member)
    assert.equal(JSON.parse(cli('whoami --json',member)).email,email)
    await interactive('auth policy passkey-only',[staff],[],member,true)
    assert.equal(cli('auth policy'),'passkey-preferred')
    cli('users disable '+email)
    await interactive('login',[staff],[],member,true)
    cli('users enable '+email)
    console.log('PASS invitation, employee cannot change policy, disabled account blocked')
    const other='totp@example.org'
    const token=JSON.parse(cli('users invite '+other+' --json')).invitation
    const seed=randomBytes(20).toString('hex'),password=randomBytes(12).toString('hex')
    const otp=code(seed)
    const totp=JSON.parse(cli('activate --stdin',member,{email:other,token,password,seed,code:otp}))
    await interactive('auth policy passkey-only',[owner],[],{},true)
    assert.equal(cli('auth policy'),'passkey-preferred')
    cli('users disable '+other)
    await interactive('auth policy passkey-only',[owner])
    assert.match(cli('users enable '+other,{},undefined,true),/409/)
    cli('roles assign admin '+other,{},undefined,true)
    cli('roles revoke admin '+admin,{},undefined,true)
    assert.equal(cli('auth policy'),'passkey-only')
    await interactive('auth policy passkey-preferred',[owner])
    cli('users enable '+other)
    cli('roles assign admin '+email)
    cli('roles revoke admin '+email)
    console.log('PASS strict MFA protects administrator access and compatible admins can rotate')
    const upgrade=await device(browser)
    await interactive('passkey add --totp',[upgrade],[other,password,code(seed,1)],member)
    await interactive('login',[upgrade],[],member)
    assert.equal(JSON.parse(cli('whoami --json',member)).email,other)
    console.log('PASS TOTP account upgrade without account recreation')
    await interactive('auth policy passkey-only',[owner])
    assert.equal(cli('auth policy'),'passkey-only')
    cli('whoami',member,undefined,true)
    for(const [route,body] of [['login',{email:other,password,code:code(seed)}],['recover',{email:other,currentPassword:password,recovery:totp.recovery,password,seed,code:otp}],['activate',{email:other,token,password,seed,code:otp}]])
      assert.equal((await post(route,body)).status,403)
    await interactive('login',[upgrade],[],member)
    await interactive('auth policy passkey-preferred',[owner])
    assert.equal(cli('auth policy'),'passkey-preferred')
    const log=JSON.parse(cli('users audit --json'))
    assert.ok(log.some(e=>e.action==='mfa-policy' && e.actor===admin))
    assert.ok(log.some(e=>e.action==='login' && e.method==='passkey' && e.actor===other))
    assert.ok(log.some(e=>e.action==='passkey' && !e.allowed))
    console.log('PASS strict policy rejects TOTP at Core, revokes old sessions and records changes')
    await interactive('down -v',[],[''])
    assert.equal(JSON.parse(cli('whoami --json')).email,admin)
    cli('down')
    cli('up')
    assert.equal(JSON.parse(cli('whoami --json')).email,admin)
    console.log('PASS cancellation and down / up preserve the administrator and session')
    await interactive('down -v',[],['y'])
    assert.match(cli('down -v --yes'),/No local installation/)
    const fresh='fresh@example.org'
    await interactive('up',[await device(browser)],['New team',fresh])
    assert.equal(JSON.parse(cli('whoami --json')).email,fresh)
    assert.equal(JSON.parse(cli('users --json')).users.length,1)
    await interactive('login',[owner],[],{},true)
    console.log('PASS confirmed reset, fresh passkey enrollment, old passkey denied')
  } finally {await browser.close()}
}
main().catch(e=>{console.error(e.message.replace(/#[\w.-]+/g,'#…').slice(0,320),e.stack.split('\n').filter(l=>l.includes('passkeys.cjs')).slice(-3).join('\n'));process.exitCode=1})
