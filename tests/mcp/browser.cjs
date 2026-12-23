// Run from the repository root after cargo build -p rootcx-core. Requires
// local Docker, Node 22+, Bun, tests/web/node_modules and Playwright Chromium.
// No existing tenant, configured identity provider or browser profile is used.
const { chromium } = require(require.resolve('playwright-core', { paths: [__dirname+'/../web'] }))
const { createHash, generateKeyPairSync, randomBytes, sign } = require('node:crypto')
const { createServer } = require('node:http')
const { execFileSync, spawn } = require('node:child_process')
const { mkdtempSync, rmSync } = require('node:fs')
const { tmpdir } = require('node:os')
const { once } = require('node:events')
const { resolve } = require('node:path')
const { setTimeout: sleep } = require('node:timers/promises')
const assert = require('node:assert/strict')

const binary = resolve(process.env.CARGO_TARGET_DIR || 'target', 'debug/rootcx-core')
const sqlImage = 'ghcr.io/rootcx/postgresql:16-pgmq1.5.0-rootcx1@sha256:0b6588e34adb8ba0b34b87cb9799e0b1c6d56fec6397a8b0fb1a3874dd523c4d'
const docker = (...args) => execFileSync('docker', args, { encoding:'utf8', stdio:['ignore','pipe','pipe'] }).trim()
const secret = () => randomBytes(32).toString('base64url')
const digest = value => createHash('sha256').update(value).digest()
const email = 'owner@example.test'
const publicWeb = {
  client_id:'https://client.invalid/oauth/client.json',name:'Web client',
  redirect_uris:['https://client.invalid/oauth/return'],metadata_document:true,
  policy:'staff',scopes:['mcp:read'],
}
const json = (res, body) => res.writeHead(200, {'content-type':'application/json'}).end(JSON.stringify(body))

async function listen(handler) {
  const server = createServer(handler)
  server.listen(0,'127.0.0.1')
  await once(server,'listening')
  return server
}

// This local issuer signs an ID token for a fixed synthetic subject and
// verifies Core's PKCE verifier. It never accepts a real account credential.
async function issuer() {
  const {publicKey, privateKey} = generateKeyPairSync('rsa',{modulusLength:2048})
  const key = {...publicKey.export({format:'jwk'}),kid:'k',use:'sig',alg:'RS256'}
  const pending = new Map()
  const b64 = obj => Buffer.from(JSON.stringify(obj)).toString('base64url')
  const idToken = nonce => {
    const now = Math.floor(Date.now()/1000)
    const data = b64({alg:'RS256',kid:'k',typ:'JWT'})+'.'+b64({iss:origin,aud:'core',nonce,
      iat:now,exp:now+60,sub:'synthetic',email,email_verified:true})
    return data+'.'+sign('RSA-SHA256',Buffer.from(data),privateKey).toString('base64url')
  }
  const server = await listen(async (req,res) => {
    const {pathname,searchParams:q} = new URL(req.url,origin)
    if (pathname === '/.well-known/openid-configuration') {
      return json(res,{ issuer:origin, authorization_endpoint:origin+'/authorize', token_endpoint:origin+'/token',
        jwks_uri:origin+'/keys', response_types_supported:['code'], subject_types_supported:['public'],
        id_token_signing_alg_values_supported:['RS256'], code_challenge_methods_supported:['S256'] })
    }
    if (pathname === '/keys') return json(res,{keys:[key]})
    if (pathname === '/authorize' && q.get('client_id') === 'core' && q.get('code_challenge_method') === 'S256') {
      const code = secret()
      const target = new URL(q.get('redirect_uri'))
      if (target.hostname !== 'localhost' || target.pathname !== '/api/v1/auth/oidc/callback')
        return res.writeHead(400).end()
      pending.set(code,{nonce:q.get('nonce'),challenge:q.get('code_challenge')})
      target.searchParams.set('state',q.get('state'))
      target.searchParams.set('code',code)
      return res.writeHead(200,{'content-type':'text/html'}).end('<a href="'+target.href.replaceAll('&','&amp;')+'">Return to Core</a>')
    }
    if (pathname === '/token' && req.method === 'POST') {
      let body = ''
      for await (const chunk of req) body+=chunk
      const form = new URLSearchParams(body)
      const grant = pending.get(form.get('code'))
      pending.delete(form.get('code'))
      if (!grant || grant.challenge !== digest(form.get('code_verifier')||'').toString('base64url'))
        return res.writeHead(400).end()
      return json(res,{token_type:'Bearer', access_token:secret(), id_token:idToken(grant.nonce)})
    }
    res.writeHead(404).end()
  })
  const origin = 'http://127.0.0.1:'+server.address().port
  return {server, origin, idToken}
}

async function enroll(page,origin,bootstrap,callbackPort) {
  const cdp = await page.context().newCDPSession(page)
  await cdp.send('WebAuthn.enable')
  await cdp.send('WebAuthn.addVirtualAuthenticator',{options:{
    protocol:'ctap2',transport:'internal',hasResidentKey:true,hasUserVerification:true,
    isUserVerified:true,automaticPresenceSimulation:true,
  }})
  const base = origin+'/api/v1/auth/native/passkey'
  const post = (path,body) => fetch(base+path,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify(body)})
  const start = await post('/start',{action:'bootstrap',organization:'Local',email,token:bootstrap})
  assert.equal(start.status,200)
  const {ticket,verifier} = await start.json()
  const path = secret()
  await page.goto(base+'#'+ticket+'.'+callbackPort+'.'+path)
  await page.getByRole('button',{name:'Create passkey'}).click()
  await page.waitForURL(u=>u.pathname==='/'+path)
  const code = new URL(page.url()).searchParams.get('code')
  const finish = await post('/finish',{code,verifier})
  assert.equal(finish.status,200)
  return (await finish.json()).accessToken
}

async function exercise(page,origin,callbackPort,kind,account,clientSecret) {
  const redirect_uri = 'http://127.0.0.1:'+callbackPort+'/return'
  const auth = {client_id:'test',resource:origin+'/mcp',redirect_uri}
  const code_verifier = secret(), state = secret()
  const query = new URLSearchParams({...auth,state,response_type:'code',scope:'mcp:read',
    code_challenge:digest(code_verifier).toString('base64url'),code_challenge_method:'S256'})
  async function login(dropCookie=false) {
    const result = await page.goto(origin+'/oauth/authorize?'+query)
    assert.equal(result.status(),200)
    assert.equal(result.headers()['cache-control'],'no-store')
    await page.getByRole('button',{name:kind==='native'?'Sign in with a passkey':'Sign in with SSO'}).click()
    if (kind==='oidc') {
      const link = page.getByRole('link',{name:'Return to Core'})
      await link.waitFor()
      if (dropCookie) await page.context().clearCookies()
      await link.click()
    }
  }
  if (kind==='oidc') {
    // Drop the browser binding as we leave Core. The provider still returns
    // the correct OAuth state, which must not authenticate another browser.
    const callback = page.waitForResponse(r=>new URL(r.url()).pathname==='/api/v1/auth/oidc/callback')
    await login(true)
    assert.equal((await callback).status(),401)
  }
  await login()
  await page.getByRole('button',{name:'Decline'}).click()
  await page.waitForURL(u=>u.pathname==='/return')
  const declined = new URL(page.url()).searchParams
  assert.ok(declined.get('state')===state && declined.get('iss')===origin && !declined.has('code'))
  assert.equal(declined.get('error'),'access_denied')
  await login()
  await page.getByText(email).waitFor()
  assert.equal(await page.getByRole('heading').innerText(),'Connect Test client?')
  await page.getByText(/review_agent/).waitFor()
  await page.getByText(/model providers.*predefined outcome/).waitFor()
  assert.equal(await page.getByText(/other_agent/).count(),0)
  assert.equal(await page.evaluate(()=>localStorage.length+sessionStorage.length),0)
  const csrf = await page.locator('input[name=csrf]').inputValue()
  const forged = await page.request.post(origin+'/oauth/consent',{
    form:{csrf,decision:'allow'},headers:{Origin:'https://other.invalid'},maxRedirects:0,
  })
  assert.equal(forged.status(),403)
  await page.getByRole('button',{name:'Allow access'}).click()
  await page.waitForURL(u=>u.pathname==='/return')
  const params = new URL(page.url()).searchParams
  assert.ok(params.get('state')===state && params.get('iss')===origin && params.has('code'))
  const token = async body => fetch(origin+'/oauth/token',{method:'POST',body:new URLSearchParams(body)})
  const grant = {...auth,grant_type:'authorization_code',code_verifier,code:params.get('code')}
  assert.equal((await token({...grant,code_verifier:secret()})).status,400)
  assert.equal((await token({...grant,resource:origin+'/other'})).status,400)
  const exchange = await token(grant)
  assert.equal(exchange.status,200)
  const first = await exchange.json()
  assert.ok(first.access_token && first.refresh_token)
  const refresh = {client_id:auth.client_id, resource:auth.resource, grant_type:'refresh_token', refresh_token:first.refresh_token}
  const rotations = await Promise.all([token(refresh),token(refresh)])
  assert.deepEqual(rotations.map(r=>r.status).sort(),[200,400])
  const winner = await rotations.find(r=>r.ok).json()
  assert.equal((await token({...refresh,refresh_token:winner.refresh_token})).status,400)
  console.log('PASS',kind,'MCP OAuth consent, code, concurrent refresh replay and family revocation')

  // Keep the approved HTTPS target offline. Extract the Location via the
  // same browser session without sending any requests to the redirect host.
  const confidential = {client_id:'private',redirect_uri:'https://client.invalid/return',resource:auth.resource}
  const authorize = async (client=confidential) => {
    const verifier = secret()
    for (const [k,v] of Object.entries(client)) query.set(k,v)
    query.set('code_challenge',digest(verifier).toString('base64url'))
    await login()
    await page.getByRole('button',{name:'Allow access'}).waitFor()
    const csrf = await page.locator('input[name=csrf]').inputValue()
    const submit = () => page.request.post(origin+'/oauth/consent',{
      form:{csrf,decision:'allow'},headers:{Origin:origin},maxRedirects:0,
    })
    const response = await submit()
    assert.equal(response.status(),303)
    assert.equal((await submit()).status(),403)
    const target = new URL(response.headers().location)
    assert.equal(target.origin+target.pathname,client.redirect_uri)
    assert.equal(target.searchParams.get('iss'),origin)
    assert.equal(target.searchParams.get('state'),state)
    return {...client,grant_type:'authorization_code',code_verifier:verifier,code:target.searchParams.get('code')}
  }
  const credentials = await authorize()
  assert.equal((await token(credentials)).status,401)
  const basic = 'Basic '+Buffer.from('private:'+clientSecret).toString('base64')
  const valid = await fetch(origin+'/oauth/token',{method:'POST',headers:{Authorization:basic},
    body:new URLSearchParams(credentials)})
  assert.equal(valid.status,200)
  const pair = await valid.json()
  assert.equal((await token({...credentials,client_secret:clientSecret})).status,400)
  const renew = async value => token({...confidential,grant_type:'refresh_token',client_secret:clientSecret,refresh_token:value})
  assert.equal((await renew(pair.refresh_token)).status,400)
  const issued = await token({...await authorize(),client_secret:clientSecret})
  assert.equal(issued.status,200)
  const {refresh_token} = await issued.json()
  if (account) {
    const path = origin+'/api/v1/mcp/grants'
    const headers = {Authorization:'Bearer '+account}
    const connections = await (await fetch(path,{headers})).json()
    assert.equal(connections.length,1)
    assert.equal(connections[0].client_id,'private')
    assert.equal((await fetch(path+'/'+connections[0].id,{headers,method:'DELETE'})).status,204)
  } else {
    const revoke = await fetch(origin+'/oauth/revoke',{method:'POST',headers:{Authorization:basic},
      body:new URLSearchParams({token:refresh_token,token_type_hint:'refresh_token'})})
    assert.equal(revoke.status,200)
  }
  assert.equal((await renew(refresh_token)).status,400)
  console.log('PASS',kind,'confidential Basic and POST, consent and code replay, explicit revocation')

  const metadata = await (await fetch(origin+'/.well-known/oauth-authorization-server')).json()
  assert.equal(metadata.client_id_metadata_document_supported,true)
  assert.equal(metadata.authorization_response_iss_parameter_supported,true)
  assert.ok(metadata.token_endpoint_auth_methods_supported.includes('none'))
  const web = {client_id:publicWeb.client_id,redirect_uri:publicWeb.redirect_uris[0],resource:auth.resource}
  const linked = await token(await authorize(web))
  assert.equal(linked.status,200)
  const rotate = value => token({...web,grant_type:'refresh_token',refresh_token:value})
  const rotated = await rotate((await linked.json()).refresh_token)
  assert.equal(rotated.status,200)
  const current = await rotated.json()
  const revoked = await fetch(origin+'/oauth/revoke',{method:'POST',
    body:new URLSearchParams({client_id:web.client_id,token:current.access_token})})
  assert.equal(revoked.status,200)
  assert.equal((await rotate(current.refresh_token)).status,400)
  console.log('PASS',kind,'pre-registered public web client, issuer, PKCE, refresh and revocation')
}

// A reviewer must have a live Core session. Exercise the actual browser
// and CLI login paths and ensure logging out invalidates renewed access too.
async function sessions(page,origin,callbackPort,account,idp) {
  const base = origin+'/api/v1/auth'
  const headers = token => ({Authorization:'Bearer '+token})
  const me = async token => (await fetch(base+'/me',{headers:headers(token)})).status
  const post = (path,body) => fetch(base+path,{method:'POST',
    headers:{'content-type':'application/json'},body:JSON.stringify(body)})
  const claims = token => JSON.parse(Buffer.from(token.split('.')[1],'base64url'))
  if (account) {
    assert.ok(claims(account).session_id)
    assert.equal(await me(account),200)
    assert.equal((await fetch(base+'/native/logout',{method:'POST',headers:headers(account)})).status,200)
    assert.equal(await me(account),401)
    console.log('PASS native session revocation')
    return
  }
  const login = async query => {
    await page.goto(base+'/oidc/rootcx/authorize'+query)
    const callback = page.waitForResponse(r=>new URL(r.url()).pathname==='/api/v1/auth/oidc/callback')
    await page.getByRole('link',{name:'Return to Core'}).click()
    return callback
  }
  const browser = await (await login('')).json()
  const path = '/callback/'+crypto.randomUUID()
  const redirect_uri = 'http://127.0.0.1:'+callbackPort+path
  await login('?'+new URLSearchParams({redirect_uri,token_delivery:'nonce'}))
  await page.waitForURL(u=>u.pathname===path)
  const nonce = new URL(page.url()).searchParams.get('auth_nonce')
  assert.ok(nonce)
  const cli = await (await post('/nonce-exchange',{nonce})).json()
  assert.equal((await post('/nonce-exchange',{nonce})).status,401)
  assert.notEqual(claims(browser.accessToken).session_id,claims(cli.accessToken).session_id)
  for (const {accessToken,refreshToken} of [browser,cli]) {
    const sid = claims(accessToken).session_id
    assert.ok(sid && sid===claims(refreshToken).session_id)
    assert.equal(await me(accessToken),200)
    assert.equal(await me(refreshToken),401)
    const refresh = await post('/refresh',{refreshToken})
    assert.equal(refresh.status,200)
    const renewed = (await refresh.json()).accessToken
    assert.equal(claims(renewed).session_id,sid)
    assert.equal(await me(renewed),200)
    assert.equal((await post('/logout',{refreshToken})).status,200)
    assert.equal(await me(accessToken),401)
    assert.equal(await me(renewed),401)
    assert.equal((await post('/refresh',{refreshToken})).status,401)
  }
  for (const audience of [undefined,origin+'/mcp']) {
    const response = await post('/oidc/token-exchange',{providerId:'rootcx',idToken:idp.idToken(),audience})
    assert.equal(response.status,200)
    const result = await response.json()
    assert.ok(!result.refreshToken && !claims(result.accessToken).session_id)
    assert.equal(await me(result.accessToken),audience ? 401 : 200)
  }
  console.log('PASS OIDC browser and CLI sessions, refresh, independent logout, sessionless direct exchange')
}

async function run(browser,kind) {
  const directory = mkdtempSync(resolve(tmpdir(),'goverun-oauth-'))
  let idp, callback, container, core, page
  try {
    const password = secret()
    container = docker('run','--rm','-d','-p','127.0.0.1::5432','-e','PGDATA=/var/lib/postgresql/pgdata',
      '-e','POSTGRES_DB=goverun','-e','POSTGRES_USER=goverun','-e','POSTGRES_PASSWORD='+password,
      '--entrypoint','/pg-entrypoint.sh',sqlImage)
    const endpoint = docker('port',container,'5432/tcp')
    assert.match(endpoint,/^127\.0\.0\.1:\d+$/)
    for (let i=0;;i++) {
      try { docker('exec',container,'pg_isready','-h',container.slice(0,12),'-U','goverun','-d','goverun'); break }
      catch { if(i>=120) throw new Error('test database unavailable'); await sleep(250) }
    }
    const spare = await listen()
    const port = spare.address().port
    await new Promise(resolve=>spare.close(resolve))
    const origin = 'http://localhost:'+port
    callback = await listen((_,res)=>res.end('Connected'))
    const callbackPort = callback.address().port
    const bootstrap = secret(), clientSecret = secret()
    if (kind==='oidc') idp = await issuer()
    const auth = idp ? {ROOTCX_OIDC_ISSUER:idp.origin,ROOTCX_OIDC_CLIENT_ID:'core',
      ROOTCX_OIDC_CLIENT_SECRET:secret(),ROOTCX_OIDC_BOOTSTRAP_SUB:'synthetic'}
      : {GOVERUN_NATIVE_AUTH:'1',GOVERUN_PASSKEY_ORIGIN:origin,GOVERUN_BOOTSTRAP_SHA256:digest(bootstrap).toString('hex')}
    core = spawn(binary,[],{cwd:directory,stdio:['ignore','pipe','pipe'],env:{
      RUST_LOG:'error',
      PATH:process.env.PATH,HOME:directory,ROOTCX_DATA_DIR:directory,ROOTCX_RESOURCES:directory,
      BUN_PATH:process.env.BUN_PATH||'bun',ROOTCX_PORT:String(port),ROOTCX_PUBLIC_URL:origin,
      ROOTCX_POOLED_INGRESS:'1',DATABASE_URL:'postgres://goverun:'+password+'@'+endpoint+'/goverun',
      GOVERUN_MCP_AGENTS:JSON.stringify(['staff','unrelated'].map(policy=>({
        policy, agent:policy==='staff'?'review_agent':'other_agent', entry:true, model:'test',
        endpoint:'https://model.invalid/responses', instructions:'Review', outcomes:['approved'],
      }))),
      GOVERUN_MCP_CLIENTS:JSON.stringify([publicWeb,{client_id:'test',name:'Test client',policy:'staff',
        redirect_uris:['http://127.0.0.1/return'],scopes:['mcp:read']},
        {client_id:'private',name:'Private client',policy:'staff',scopes:['mcp:read'],
          redirect_uris:['https://client.invalid/return'],client_secret_sha256:digest(clientSecret).toString('hex')}]),...auth,
    }})
    let errors = ''
    const diagnostic = chunk => { errors = (errors+chunk).slice(-600) }
    core.stdout.on('data',diagnostic)
    core.stderr.on('data',diagnostic)
    for (let i=0;;i++) {
      if(core.exitCode!==null || i>=120) throw new Error('Core did not start '+errors.replace(/[\w-]{25,}/g,'…').slice(-260))
      const ready = await fetch(origin+'/.well-known/oauth-authorization-server').catch(()=>null)
      if (ready?.ok) break
      await sleep(250)
    }
    page = await browser.newPage()
    page.setDefaultTimeout(10000)
    const account = kind==='native' ? await enroll(page,origin,bootstrap,callbackPort) : null
    await exercise(page,origin,callbackPort,kind,account,clientSecret)
    await sessions(page,origin,callbackPort,account,idp)
  } finally {
    if (core && core.exitCode===null && !core.signalCode) {
      const done = once(core,'exit')
      core.kill()
      await done
    }
    idp?.server.close()
    callback?.close()
    if(container) docker('stop','-t','2',container)
    rmSync(directory,{recursive:true,force:true})
    await page?.close()
  }
}

async function main() {
  const endpoint = process.env.DOCKER_HOST || docker('context','inspect','--format','{{.Endpoints.docker.Host}}')
  assert.ok(endpoint.startsWith('unix://'),'Use a local Docker engine')
  delete process.env.DOCKER_CONTEXT
  process.env.DOCKER_HOST = endpoint
  const browser = await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH})
  try {
    await run(browser,'native')
    await run(browser,'oidc')
  } finally { await browser.close() }
}

main().catch(e=>{
  console.error(e.message.split('\n')[0].replace(/[\w-]{25,}/g,'…'), e.stack.split('\n').filter(l=>l.includes('browser.cjs')).slice(-3))
  process.exitCode = 1
})
