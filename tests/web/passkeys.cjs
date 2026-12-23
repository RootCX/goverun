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
async function interactive(args,devices,answers=[],env={},fail=false,guide) {
  // A real terminal is required to exercise hidden input and bootstrap.
  const manual=!args || args.startsWith('down') || args==='guide' || args==='deploy' ? [] : ['--no-browser']
  const child=spawn('python3',['-c','import os,pty,sys;sys.exit(os.waitstatus_to_exitcode(pty.spawn(sys.argv[1:])))','goverun',...args.split(' ').filter(Boolean),...manual],
    {env:{...process.env,...env,TERM:guide?'xterm':'dumb',NO_COLOR:'1',CI:''},stdio:['pipe','pipe','pipe']})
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
    async function authenticate({page},last=true){
      const link=(await until(/http:\/\/localhost:\d+\/api\/v1\/auth\/native\/passkey#[\w-]+\.\d+\.[\w-]+/))[0]
      assert.equal(new URL(link).origin,origin)
      await page.goto(link)
      await page.locator('#go').waitFor({timeout:5000})
      await page.locator('#go').click()
      await page.waitForURL(u=>u.hostname==='127.0.0.1',{timeout:8000})
      assert.equal(await page.locator('h1').innerText(),fail?'Could not complete the request':last?'You’re signed in':'Identity verified')
    }
    for (const device of devices) await authenticate(device,device===devices.at(-1))
    if (guide) await guide(until,s=>child.stdin.write(s),authenticate)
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

async function expenses(browser,owner,until,send,authenticate) {
  const account='traveler@example.org'
  const employee=await device(browser)
  async function open({page},email) {
    const link=(await until(/http:\/\/expenses\.localhost:\d+\/\.goverun\/login#[\w-]+/,150000))[0]
    await page.goto(link)
    await page.getByText(email,{exact:true}).waitFor({timeout:8000})
  }
  async function add({page},description,amount) {
    await page.getByLabel('Description').fill(description)
    await page.getByLabel('Amount').fill(amount)
    await page.getByRole('button',{name:'Add expense'}).click()
  }
  await until(/Finish setup/)
  send('\r')
  await until(/deploy it locally.*: /)
  send('y\r')
  await open(owner,'fresh@example.org')
  await add(owner,'Train ticket','42')
  await owner.page.getByText('Train ticket',{exact:true}).waitFor()
  await until(/Second email.*: /)
  send(account+'\r')
  await until(/grant read access.*: /)
  send('y\r')
  await authenticate(employee)
  await open(employee,account)
  assert.equal(await employee.page.getByText('Train ticket',{exact:true}).count(),0)
  await add(employee,'Taxi','15.50')
  await employee.page.getByText(/Permission denied/).waitFor()
  await until(/Allow .*expenses.*: /)
  send('y\r')
  await until(/Revoke access.*: /)
  await employee.page.getByRole('button',{name:'Add expense'}).click()
  await employee.page.getByText('Taxi',{exact:true}).waitFor()
  assert.equal(await employee.page.getByText('Train ticket',{exact:true}).count(),0)
  send('y\r')
  await until(/Press Enter to inspect.*: /)
  assert.equal((await employee.page.reload()).status(),403)
  send('\r')
  await until(/users audit/)
  assert.match(cli('audit expenses --user '+account+' --denied'),/Denied by Goverun/)
  assert.equal(JSON.parse(cli('audit expenses --user '+account+' --changes --json')).length,1)
  console.log('PASS Expenses, isolated passkeys, private rows, live grants, revocation and audit')
}

async function developer(until,send) {
  await until(/Finish setup/)
  send('\x1b[B\r')
  await until(/App directory: /)
  send('portal\r')
  await until(/Run a local trial.*: /)
  send('y\r')
  await until(/Local deployment verified · temporary project removed/,150000)
  await until(/Deploy to this local server.*: /)
  send('y\r')
  await until(/goverun login portal/,150000)
  assert.ok(JSON.parse(cli('ps --json')).some(a=>a.app==='portal' && a.status==='running'))
  console.log('PASS existing app, isolated trial and explicit local deployment')
}

async function previewInstallations() {
  const root=require('node:path').resolve('bin/lib/node_modules/goverun')
  const {tenantValues}=await import(root+'/install.mjs')
  const {buildProfile}=await import(root+'/build-setup.mjs')
  const file=home+'/preview-kubeconfig'
  require('node:fs').writeFileSync(file,JSON.stringify({
    apiVersion:'v1',kind:'Config',contexts:[{name:'preview',context:{cluster:'preview'}}],
    clusters:[{name:'preview',cluster:{server:'https://preview.invalid'}}]
  }),{flag:'wx'})
  for (const platform of ['1','2']) {
    await interactive('',[],[],{KUBECONFIG:file},false,async (until,send)=>{
      await until(/Install Goverun for your team/)
      send('3')
      await until(/  2  OpenShift/)
      send(platform)
      for (const field of [/Kubeconfig .*: /,/Cluster context .*: /,/Dedicated namespace .*: /]) {
        await until(field)
        send('\r')
      }
      await until(/Use a Helm values file/)
      send('1')
      await until(/Core hostname .*: /)
      send('core.example.com\r')
      await until(/App domain .*: /)
      send('apps.example.com\r')
      await until(platform==='1' ? /Ingress class \[traefik\]: / : /Ingress class \[openshift-default\]: /)
      send('\r')
      await until(/Ingress controller namespace .*: /)
      send('\r')
      await until(/Controller pod label .*: /)
      send('\r')
      await until(/Private registry project .*: /)
      send('registry.example.com/finance\r')
      await until(/Core  https:\/\/core.example.com/)
      await until(platform==='1' ? /Git builds  gvisor/ : /Git builds  kata/)
      await until(/Independent approval required/)
      await until(/Check prerequisites on preview.*: /)
      send('n\r')
    })
    const openshift=platform==='2'
    const values=tenantValues(openshift,buildProfile(openshift,'registry.example.com/finance'),{
      host:'core.example.com',apps:'apps.example.com',controller:openshift?'openshift-default':'traefik',
      namespace:'ingress-system',selector:'app=router'
    })
    values.builds.controllerEgress=[{cidr:'192.0.2.1/32',port:443}]
    values.builds.https=[{host:'mirror.example.org',ip:'192.0.2.2'}]
    values.builds.caBundle='mirror-trust-bundle'
    values.builds.controllerCA='controller-trust-bundle'
    const render=spawnSync('helm',['install','goverun',root+'/operator/goverun.tgz','--namespace','preview',
      '--dry-run=client','-f','-','-o','json'],{encoding:'utf8',input:JSON.stringify(values),env:{...process.env,KUBECONFIG:file}})
    assert.equal(render.status,0,render.stderr)
    const {manifest}=JSON.parse(render.stdout)
    const resources=manifest.split(/^---$/m)
    const mirror=resources.find(doc=>doc.includes('name: build-ca, namespace: preview-builds'))
    const controller=resources.find(doc=>doc.includes('metadata: {name: goverun-builds}'))
    assert.match(mirror,/mirror-trust-bundle/)
    assert.doesNotMatch(mirror,/controller-trust-bundle/)
    assert.match(controller,/controller-trust-bundle/)
    assert.doesNotMatch(controller,/mirror-trust-bundle/)
    assert.match(controller,/mirror\.example\.org/)
    assert.match(manifest,/GOVERUN_VERIFY_SOURCE/)
    assert.match(manifest,/GOVERUN_BUILDS, value: "required"/)
    assert.match(manifest,openshift?/runtimeClassName: "kata"/:/runtimeClassName: "gvisor"/)
    assert.equal(manifest.includes('kind: SecurityContextConstraints'),openshift)
    assert.equal(manifest.includes('virtio_fs_extra_args'),openshift)
  }
  assert.ok(!require('node:fs').existsSync(home+'/pki'))
  console.log('PASS Kubernetes and OpenShift Helm previews without cluster access')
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
    const second=await device(browser)
    await interactive('up',[second],['New team',fresh],{},false,expenses.bind(null,browser,second))
    assert.equal(JSON.parse(cli('whoami --json')).email,fresh)
    assert.equal(JSON.parse(cli('users --json')).users.length,2)
    await interactive('',[],[],{},false,async (until,send)=>{
      await until(/Try Goverun locally/)
      await until(/Docker Compose/)
      await until(/Connect to your organization/)
      await until(/Install Goverun for your team/)
      send('1')
      await developer(until,send)
    })
    await interactive('',[],[],{},false,async (until,send)=>{
      await until(/Install Goverun for your team/)
      send('2')
      await until(/Organization URL: /)
      send('http://company.example.org\r')
      await until(/Enter the server address/)
      await until(/Organization URL: /)
      send('\r')
    })
    await interactive('',[],[],{},false,async (until,send)=>{
      await until(/Install Goverun for your team/)
      send('3')
      await until(/Which platform runs your cluster/)
      await until(/Kubernetes/)
      await until(/OpenShift/)
      send('q')
    })
    console.log('PASS welcome menu, local deployment, invalid company URL and cancelled cluster setup')
    await interactive('deploy',[],[],{},false,async (until,send)=>{
      await until(/Where do you want to deploy/)
      await until(/This computer/)
      send('1')
      await until(/Organization URL: /)
      send('http://insecure.example.org\r')
      await until(/Enter the server address/)
      await until(/Organization URL: /)
      send('\r')
    })
    console.log('PASS first deploy asks for a destination and rejects insecure company URLs')
    await previewInstallations()
    await interactive('guide',[],[],{},false,async (until,send)=>{
      await until(/Finish setup/)
      send('2')
      await until(/App directory: /)
      send('\r')
      await until(/Use the Goverun skill to connect my existing app/)
      await until(/goverun deploy --local/)
    })
    await interactive('guide',[],[],{},false,async (until,send)=>{
      await until(/Finish setup/)
      send('q')
      await until(/guide to come back/)
    })
    assert.equal(JSON.parse(cli('users --json')).users.length,2)
    assert.equal(JSON.parse(cli('ps --json')).length,2)
    await interactive('login',[owner],[],{},true)
    console.log('PASS confirmed reset, fresh passkey enrollment, old passkey denied')
  } finally {await browser.close()}
}
main().catch(e=>{console.error(e.message.replace(/#[\w.-]+/g,'#…').slice(0,320),e.stack.split('\n').filter(l=>l.includes('passkeys.cjs')).slice(-3).join('\n'));process.exitCode=1})
