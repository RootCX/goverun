import { createHash, randomBytes } from 'node:crypto'
import { existsSync, mkdirSync, readdirSync, readFileSync, unlinkSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { createInterface } from 'node:readline/promises'
import { Writable } from 'node:stream'
import { parseArgs } from 'node:util'
import { accessToken, coreOrigin, printLink, remote, saveSession, sessionFile } from './remote.mjs'
import { passkey } from './passkeys.mjs'
import { authenticatorCode } from './authenticator.mjs'
import { inputPrompt, launcher, safe } from './display.mjs'

export function localOrigin() {
  const port = process.env.GOVERUN_CORE_PORT ?? '9100'
  if (!/^[1-9]\d{0,4}$/.test(port) || Number(port)>65535) throw new Error('Invalid local Core port.')
  return 'http://127.0.0.1:'+port
}

export const accountFile = home => join(home,'.goverun','accounts.json')
const setupKey = home => join(home,'.goverun','bootstrap.key')

// Docker can replace Core during deployment. Its signing and encryption
// keys must survive recreation and must never be mounted into an app.
export function prepareAccounts(home,project) {
  const path = accountFile(home)
  if (existsSync(path)) return
  mkdirSync(dirname(path),{mode:0o700,recursive:true})
  if (readdirSync(dirname(path)).some(name=>existsSync(join(dirname(path),name,'app.yaml'))))
    throw new Error('This profile contains legacy apps. Use a fresh GOVERUN_HOME, GOVERUN_PROJECT and port pair. Your existing apps are unchanged.')
  const key = setupKey(home)
  if (!existsSync(key)) writeFileSync(key,randomBytes(32).toString('base64url'),{flag:'wx',mode:0o600})
  const password=randomBytes(32).toString('hex')
  const database='postgres://goverun:'+password+'@postgres:5432/goverun'
  const env = {
    DATABASE_URL:database,
    GOVERUN_NATIVE_AUTH:'1',
    GOVERUN_BOOTSTRAP_SHA256:createHash('sha256').update(readFileSync(key)).digest('hex'),
    ROOTCX_MASTER_KEY:randomBytes(32).toString('hex'),
    ROOTCX_JWT_SECRET:randomBytes(32).toString('hex')
  }
  writeFileSync(path,JSON.stringify({
    'x-goverun':{project,origin:localOrigin()},
    volumes:{'postgres-data':{labels:{'io.goverun.profile':randomBytes(16).toString('hex')}}},
    services:{
      core:{environment:env},postgres:{environment:{POSTGRES_PASSWORD:password}},
      operator:{environment:{LOCAL_DATABASE_URL:database}}
    }
  }),{flag:'wx',mode:0o600})
}

async function request(server,path,body,options,method=body ? 'POST' : 'GET') {
  const headers = {'content-type':'application/json'}
  // Compose may recreate the local Core between authentication and app login.
  if (server.protocol==='http:') headers.connection='close'
  if (options) headers.authorization='Bearer '+(options.accessToken ?? accessToken(server,options['token-file']))
  const response = await fetch(new URL('/api/v1/'+path,server),{
    method,body:Buffer.isBuffer(body) ? body : body && JSON.stringify(body),headers,
    redirect:'error',signal:AbortSignal.timeout(20000)
  }).catch(()=>{throw new Error('Cannot reach Goverun at '+server.origin+'. Check the address and TLS certificate.')})
  if (!response.ok) {
    if (path.startsWith('mcp/')) {
      const approval=path.startsWith('mcp/approvals')
      const hints={
        400:approval ? 'Supply the pending proposal JSON on standard input.' : 'Check the connection ID, registered client or policy.',
        401:'Sign in again with goverun login.',
        403:approval ? 'Check reviewer permissions and the original proposal. The request, record version or connection may no longer be valid.' :
          'Use a signed-in human account with the required MCP permission.',
        404:'Check the server and its managed MCP configuration.',
        409:'The confirmation does not match the current selection. Preview it again.'
      }
      const trace=response.headers.get('x-rootcx-trace')
      throw new Error('HTTP '+response.status+' · '+(hints[response.status] ?? 'Check Core status.')+
        (uuid.test(trace) ? ' Trace '+trace : ''))
    }
    if (path==='auth/native/passkey/finish') {
      if (response.status===409) throw new Error('Some active accounts still need a passkey. Run goverun users to check their sign-in methods.')
      if (response.status===401) throw new Error('Passkey verification failed. Check the account and try again.')
    }
    const hints={
      400:path.endsWith('/grants') ? 'Check the app policy. Deletion requires explicit permission on a private table.' :
        'Check the email, password length and supplied fields.',
      401:options ? 'Sign in again with goverun login.' : 'Check your credentials and use a fresh authenticator code. After five failures wait five minutes.',
      403:'Your account cannot perform this action.',
      404:'Account, application or feature not found. Check the server and invitation status.',
      409:path==='accounts/enable' ? 'Check whether the account has a passkey required by your policy.' :
        path.startsWith('roles/') ? 'Check that the email identifies a single account and the sign-in policy allows this change.' :
        path.endsWith('/grants') ? 'Check that the email identifies a single account, then check the data policy and other roles.' :
        'Check the organization, existing account or administrator role.',
      503:'Core is busy or unavailable. Try again.'
    }
    throw Object.assign(new Error('HTTP '+response.status+' · '+(hints[response.status] ?? 'Check Core status.')),{status:response.status})
  }
  if (method==='DELETE' && response.status===204) return
  if (path.startsWith('mcp/approvals')) {
    // Keep every numeric token exact when redisplaying and resubmitting a proposal.
    const text=await response.text()
    try {
      const data=JSON.parse(text,(_,value,context)=>typeof value==='number' ? JSON.rawJSON(context.source) : value)
      return {...data,trace:response.headers.get('x-rootcx-trace')}
    } catch {throw new Error('Invalid approval reply from Core.')}
  }
  return response.json().catch(()=>{throw new Error('Invalid reply from Core.')})
}

async function credentials(action,token,lost,createPasskey=false,email) {
  if (!process.stdin.isTTY || !process.stderr.isTTY)
    throw new Error('Run this command in an interactive terminal or supply the enrollment JSON with --stdin.')
  let hidden = false
  const output = new Writable({ write(chunk,encoding,done) {
    if (!hidden) process.stderr.write(chunk)
    done()
  }})
  const rl=createInterface({input:process.stdin,output,terminal:true,historySize:0})
  rl.on('SIGINT',()=>{rl.close();process.exit(130)})
  async function ask(message,secret=false) {
    const prompt=inputPrompt(message,secret)
    if (!secret) {
      // readline redraws the whole line, including the prompt, when editing.
      let answer
      do { answer=(await rl.question(prompt)).trim() } while (!answer)
      return answer
    }
    process.stderr.write(prompt)
    hidden=true
    const text=await rl.question('')
    hidden=false
    process.stderr.write('\n')
    return text
  }
  try {
    const data={}
    if (action==='bootstrap') {
      process.stderr.write('\n')
      data.organization=await ask('Organization name')
    }
    data.email=email ?? await ask(action==='bootstrap' ? 'Administrator email' : 'Email')
    if (action==='login') return {...data,password:await ask('Password',true),code:await ask('Authenticator code',true)}
    if (action==='recover') {
      data.recovery=await ask('Recovery code',true)
      if (lost) data.currentPassword=await ask('Current password',true)
      else data.currentCode=await ask('Current authenticator code',true)
    } else data.token=token ?? await ask(action==='bootstrap' ? 'Installation key' : 'Invitation code',true)
    if (createPasskey) return data
    for (;;) {
      const password=await ask('New password (8 characters minimum)',true)
      if (Buffer.byteLength(password)>512) console.error('Password is too long. Try a shorter one.')
      else if ([...password].length<8) console.error('Use at least 8 characters.')
      else if (password!==await ask('Confirm password',true)) console.error('Passwords do not match. Try again.')
      else {
        data.password=password
        break
      }
    }
    const key=randomBytes(20)
    data.seed=key.toString('hex')
    data.code=await authenticatorCode(data.email,key,ask)
    return data
  } finally {rl.close()}
}

async function authenticate(server,action,v,token,status,email) {
  const useTotp=v.totp || v.stdin || action==='recover'
  if (!v.stdin) {
    status??=await request(server,'auth/native/status')
    if (useTotp && status.policy==='passkey-only') throw new Error('Your organization requires a passkey.')
    if ((!useTotp || action==='add') && !status.passkeys)
      throw new Error('Passkeys are unavailable. Update Core and configure its passkey origin, or use --totp if allowed.')
  }
  let result
  if (useTotp && action!=='add') {
    let data
    if (v.stdin) {
      try {data=JSON.parse(readFileSync(0,'utf8'))} catch {throw new Error('Expected credentials as JSON on standard input.')}
      if (token) data.token=token
    } else data=await credentials(action,token,v['lost-authenticator'],false,email)
    result=await request(server,'auth/native/'+action,data)
  } else {
    let data
    if (action==='bootstrap'||action==='activate') {
      data={action,...await credentials(action,token,false,true,email)}
    } else if (action==='add' && v.totp) {
      data={...await credentials('login'),addPasskey:true}
    } else {
      data={action:'authenticate',purpose:action}
    }
    result=await passkey(server,data,v['no-browser'],request)
  }
  return result
}

async function signIn(server,action,v,token,status) {
  const result=await authenticate(server,action,v,token,status)
  const file=saveSession(server,result.accessToken)
  if (v.stdin) console.log(JSON.stringify({email:result.email,recovery:result.recovery,session:file}))
  else {
    console.error('Signed in as '+safe(result.email)+' on '+server.origin)
    if (result.recovery) console.error('\nSave this one-time recovery code in a password manager.\n'+safe(result.recovery)+'\n')
    if (action==='login') console.log(file)
    if (!v.totp && ['activate','bootstrap'].includes(action))
      console.error('Keep a second way to sign in. Run '+launcher+' passkey add to register another authenticator.')
    if (action==='add') console.error('Passkey added. Next time, run goverun login.')
    if (action.startsWith('passkey-')) console.error('Organization policy · '+action)
  }
}

export async function initialize(home,options) {
  const server=coreOrigin(localOrigin())
  const status=await request(server,'auth/native/status')
  const path=setupKey(home)
  if (status.initialized===false) {
    if (!existsSync(path)) throw new Error('The local setup key is missing. Restore your original Goverun profile.')
    await signIn(server,'bootstrap',options,readFileSync(path,'utf8'),status)
  } else if (status.initialized!==true) throw new Error('Could not confirm the organization on this server.')
  if (existsSync(path)) unlinkSync(path)
  if (!options.stdin && status.initialized) {
    console.log('Run '+launcher+' whoami to check your session or '+launcher+' login to sign in.')
    if (status.passkeys && status.policy!=='passkey-only') console.log('Already using a password and an authenticator app? Run '+launcher+' passkey add --totp.')
  }
  return !status.initialized
}

export async function localAdministrator() {
  const server=coreOrigin(localOrigin())
  if (process.env.GOVERUN_TOKEN) throw new Error('Unset GOVERUN_TOKEN and sign in locally with goverun login.')
  await request(server,'accounts',undefined,{})
  return sessionFile(server)
}

// Keep the second account's session in memory. The CLI stays signed in as the administrator.
export async function activateLocalMember(email,options) {
  const server=coreOrigin(localOrigin())
  const {users}=await request(server,'accounts',undefined,{})
  if (users.some(u=>u.email.toLowerCase()===email))
    throw new Error('That address already has an account or invitation. Use a new address.')
  const {invitation}=await request(server,'accounts/invite',{email},{})
  const member=await authenticate(server,'activate',options,invitation,undefined,email)
  if (member.email?.toLowerCase()!==email || !member.accessToken) throw new Error('Could not verify the new account.')
  if (member.recovery) console.error('Save the new account’s recovery code privately.\n'+safe(member.recovery))
  return async app => {
    const link=await request(server,'apps/'+app+'/web-session',{}, {accessToken:member.accessToken})
    printLink(link,app,true)
  }
}

export async function localMapping(command,app,args) {
  const [email,id]=args
  if (args.length!==2 || !email.includes('@') || !/^[1-9]\d{0,18}$/.test(id)) throw new Error('Supply an account email and positive customer ID.')
  const server=coreOrigin(localOrigin())
  const {users}=await request(server,'accounts',undefined,{})
  const user=users.find(u=>u.email===email.toLowerCase())
  if (!user?.id) throw new Error('Activate this account first.')
  const {data}=await request(server,'console/apps/'+app+'/describe',undefined,{})
  return remote(command,app,{server:server.origin,plan:data.plan},[user.id,id])
}

const uuid=/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/
const sha256=/^[0-9a-f]{64}$/

// Keep terminal controls visible as escapes. Removing them would change the
// apparent content of a field being approved. JSON.stringify escapes C0.
function reviewText(value) {
  return JSON.stringify(value,null,2).replace(/[\x7f-\x9f\p{Cf}\p{Zl}\p{Zp}]/gu,
    s=>s.split('').map(c=>'\\u'+c.charCodeAt(0).toString(16).padStart(4,'0')).join(''))
}

async function approval(api,server,action,v) {
  if (process.stdin.isTTY) throw new Error('Supply the pending proposal privately on standard input, e.g. < proposal.json.')
  const chunks=[]
  let size=0
  for await (const chunk of process.stdin) {
    size+=chunk.length
    if (size>32768) throw new Error('A proposal cannot exceed 32 KiB.')
    chunks.push(chunk)
  }
  if (!size) throw new Error('Missing proposal on standard input.')
  const {id,email}=await api('auth/me')
  const {trace,...review}=await api('mcp/approvals/review',Buffer.concat(chunks))
  const {mandateId,requestId,requesterId,operation,values,record}=review
  if (review.status!=='pending' || !uuid.test(id) || !uuid.test(mandateId) || !uuid.test(requestId) ||
      !uuid.test(requesterId) || id===requesterId || !operation || !values || !record?.id || !sha256.test(record.version))
    throw new Error('Invalid review from Core. No decision submitted.')
  // Bind the displayed projection, the complete proposal and the signed-in
  // reviewer. Fetch them again and compare before sending a decision.
  const context={server:server.origin,reviewer:{id,email},review}
  const plan=createHash('sha256').update(JSON.stringify(context)).digest('hex')
  if (action==='review') {
    if (v.json) return console.log(reviewText({...context,trace,plan}))
    console.log('Pending MCP request · '+safe(email)+' on '+server.origin)
    console.log(reviewText(review))
    console.log('Review SHA-256   '+plan)
    console.log('To decide, run goverun approvals approve or reject with --confirm and this SHA-256, using the same proposal on standard input.')
    return
  }
  if (v.confirm!==plan) throw new Error('Server, reviewer or proposal differs from the review. Review it again. No decision submitted.')
  const approve=action==='approve'
  const result=await api('mcp/approvals',{mandateId,requestId,operation,values,record,approve})
  if (result.mandateId!==mandateId || result.requestId!==requestId || result.record?.id!==record.id ||
      result.record.version!==record.version || result.status!==(approve ? 'created' : 'rejected'))
    throw new Error('Unexpected decision receipt. Check the audit trail before retrying.')
  if (v.json) return console.log(reviewText({...result,reviewer:context.reviewer,server:server.origin}))
  console.log((approve ? 'Record created' : 'Request rejected')+' · '+requestId+' · '+safe(email)+' on '+server.origin)
  console.log('Trace   '+safe(result.trace))
}

async function mcpCommand(command,args) {
  const string={type:'string'},flag={type:'boolean'}
  const use=()=>{throw new Error('Check goverun '+command+' --help.')}
  const options={server:string,'token-file':string,json:flag,confirm:string}
  if (command==='connections') Object.assign(options,{admin:flag,user:string,client:string,policy:string,all:flag,after:string})
  let parsed
  try {parsed=parseArgs({args,allowPositionals:true,options,tokens:true})} catch {use()}
  const {values:v,positionals:a,tokens}=parsed
  if (tokens.filter(t=>t.kind==='option').length!==Object.keys(v).length ||
      Object.values(v).some(value=>!value) || (v.confirm && !sha256.test(v.confirm))) use()
  const server=coreOrigin(v.server ?? process.env.GOVERUN_SERVER ?? localOrigin())
  // Pin one credential for the account check, preview and action.
  const api=(path,body,method)=>{
    v.accessToken??=accessToken(server,v['token-file'])
    return request(server,path,body,v,method)
  }
  const [action,id]=a
  if (command==='approvals') {
    if (a.length!==1 || !['review','approve','reject'].includes(action) || (action==='review')===!!v.confirm) use()
    return approval(api,server,action,v)
  }
  const filters=['user','client','policy'].filter(key=>v[key])
  if (a.length>2 || (id!==undefined && !uuid.test(id)) || (v.user && !uuid.test(v.user)) ||
      (v.after && !uuid.test(v.after)) || filters.length>1) use()
  if (v.admin) {
    const path='mcp/admin/grants'
    if (!a.length) {
      if (v.confirm || v.all) use()
      const query=new URLSearchParams()
      for (const key of [...filters,'after']) if (v[key]) query.set(key,v[key])
      const page=await api(path+'?'+query)
      if (v.json) return console.log(reviewText(page))
      console.log('Tenant MCP connections · '+server.origin+' · '+page.grants.length+' on this page')
      for (const g of page.grants) {
        console.log([g.id,g.client_id,g.scope].map(safe).join('  '))
        console.log('  '+safe(g.email)+'  '+safe(g.user_id)+'  policy '+safe(g.policy)+'  expires '+safe(g.expires_at))
      }
      if (page.next) console.log('Next page · repeat with --after '+safe(page.next))
      return
    }
    if (action!=='revoke' || v.after || filters.length+Number(!!id)+Number(!!v.all)!==1) use()
    const kind=id ? 'grant' : v.all ? 'all' : filters[0]
    const target=v.all ? {kind} : {kind,id:id ?? v[kind]}
    const me=await api('auth/me')
    const result=await api(path+'/revoke',{target,confirm:v.confirm})
    if (v.json) return console.log(reviewText({...result,server:server.origin,operator:{id:me.id,email:me.email}}))
    console.log((result.revoked ? 'Revoked' : 'Preview only')+' · '+safe(me.email)+' on '+server.origin)
    console.log('Target   '+(v.all ? 'ENTIRE TENANT' : kind+' '+safe(target.id)))
    console.log('Connections   '+safe(result.count)+'   Trace   '+safe(result.trace))
    if (!result.revoked && result.count) console.log('To revoke this selection, repeat with --confirm '+safe(result.plan))
    return
  }
  if (filters.length || v.after || v.all || v.confirm) use()
  if (!a.length) {
    const grants=await api('mcp/grants')
    if (v.json) return console.log(JSON.stringify(grants,null,2))
    if (!grants.length) return console.log('No active MCP connections.')
    for (const g of grants) console.log([g.id,g.client_id,g.scope,'expires '+g.expires_at].map(safe).join('  '))
    return
  }
  if (a.length!==2) use()
  if (action==='revoke') {
    if (!(await api('mcp/grants')).some(g=>g.id===id)) throw new Error('No active connection with that ID on your account.')
    await api('mcp/grants/'+id,undefined,'DELETE')
    return console.log(v.json ? JSON.stringify({id,active:false}) : 'Disconnected · '+id)
  }
  if (action==='trace') {
    // A tenant-wide intervention can have more events than one audit page.
    const events=[]
    let after=0
    for (;;) {
      const page=await api('audit/evidence?trace='+id+'&limit=500&after='+after)
      events.push(...page)
      if (page.length<500) break
      const next=page.at(-1).id
      if (!Number.isSafeInteger(next) || next<=after) throw new Error('Invalid audit cursor from Core.')
      after=next
    }
    if (v.json) return console.log(reviewText(events))
    if (!events.length) return console.log('No events for this trace.')
    for (const e of events) {
      const status=e.allowed==null ? '' : e.allowed ? 'allowed' : 'denied'
      const path=e.authority?.chain
      const target=Array.isArray(path) ? path.join(' → ') : e.app_id
      console.log([e.at,e.kind,e.action,status,target,e.details?.outcome,e.actor,e.subject,e.details?.grant_id].filter(Boolean).map(safe).join('  '))
    }
    return
  }
  use()
}

export async function signedIn(server) {
  if (!existsSync(sessionFile(server))) return false
  try {
    await request(server,'auth/me',undefined,{})
    return true
  } catch (error) {
    if (error.status===401) return false
    throw error
  }
}

export async function accountCommand(command,args,appId,state) {
  if (command==='connections' || command==='approvals') return mcpCommand(command,args)
  const string={type:'string'},flag={type:'boolean'}
  const {values:v,positionals:a}=parseArgs({args,allowPositionals:true,options:{
    server:string,'token-file':string,stdin:flag,totp:flag,'no-browser':flag,'lost-authenticator':flag,json:flag,provider:string
  }})
  const server=coreOrigin(v.server ?? process.env.GOVERUN_SERVER ?? localOrigin())
  if (v.provider && command!=='login') throw new Error('Use --provider with goverun login.')
  const [action,email,...rest]=a
  const use=()=>{throw new Error('Check goverun '+command+' --help.')}
  if ((v.totp || v['no-browser']) && (!['setup','activate','login','passkey','auth'].includes(command) ||
      v.stdin || v.provider || v['token-file'] || (v.totp && v['no-browser'] && command!=='passkey'))) use()
  if (command==='passkey') {
    if (a.length!==1 || action!=='add' || v.stdin || v['token-file'] || v['lost-authenticator']) use()
    return signIn(server,'add',v)
  }
  if (command==='auth') {
    if (action!=='policy' || rest.length || v.stdin || v.totp || v['token-file'] || v['lost-authenticator']) use()
    const policy=a[1]
    if (policy===undefined) return console.log((await request(server,'auth/native/status')).policy)
    if (!['passkey-only','passkey-preferred'].includes(policy)) use()
    return signIn(server,policy,v)
  }
  if (v.stdin && !['setup','activate','login','recover'].includes(command)) use()
  if (v['lost-authenticator'] && command!=='recover') use()
  if (command==='login' && action) {
    if (a.length!==1 || v.stdin || v.provider || v.totp || v['no-browser']) use()
    return remote('login',appId(action,true),{...v,server:server.origin},[])
  }
  if (['setup','activate','login','recover'].includes(command)) {
    if (a.length || v['token-file']) use()
    if (command==='login' && !(await request(server,'auth/mode')).native) {
      if (v.stdin || v.totp || v['no-browser']) throw new Error('Use goverun login with your company provider.')
      return remote('login',null,{...v,server:server.origin},[])
    }
    return signIn(server,command==='setup' ? 'bootstrap' : command,v)
  }
  const api=(path,body)=>request(server,path,body,v)
  if (command==='logout' || command==='whoami') {
    if (a.length) use()
    if (command==='whoami') {
      const me=await api('auth/me')
      if (!v.json) return console.log(safe(me.email)+'  '+server.origin)
      // Only a signed-in local administrator can deploy from the default profile.
      const local = !v.server && !process.env.GOVERUN_SERVER && !v['token-file'] &&
        !process.env.GOVERUN_TOKEN && existsSync(accountFile(state))
      const grants = local ? (await api('permissions')).permissions : []
      return console.log(JSON.stringify({...me,canDeployLocally:Array.isArray(grants) && grants.includes('*')}))
    }
    if (v['token-file'] || process.env.GOVERUN_TOKEN) throw new Error('Use the saved CLI session for logout.')
    const {native}=await request(server,'auth/mode')
    if (native!==false) await api('auth/native/logout',{})
    unlinkSync(sessionFile(server))
    return console.log(native===false
      ? 'Signed out of this CLI. Your identity provider session is unchanged.'
      : 'Signed out of all native sessions.')
  }
  if (command==='users') {
    if (action==='audit' && a.length===1) {
      const events=await api('accounts/audit')
      if (v.json) return console.log(JSON.stringify(events,null,2))
      console.log('Recent account activity · '+events.length+' events')
      for (const e of events) {
        const scope=e.app ? '  '+safe(e.app)+'  '+safe(e.role) : ''
        console.log(safe(e.at).slice(0,19)+'Z  '+(e.allowed?'Allowed':'Denied ')+'  '+safe(e.action).padEnd(10)+'  '+
          safe(e.actor ?? 'Unverified')+' → '+safe(e.account)+scope+(e.method?' · '+safe(e.method):''))
      }
      return
    }
    if (!action || (action==='list' && a.length===1)) {
      const {organization,users}=await api('accounts')
      if (v.json) return console.log(JSON.stringify({organization,users},null,2))
      console.log(safe(organization)+'  ·  '+users.length+' accounts')
      const width=users.reduce((n,u)=>Math.max(n,safe(u.email).length),5)
      console.log('EMAIL'.padEnd(width)+'  STATUS    MFA           ROLE')
      for (const u of users)
        console.log(safe(u.email).padEnd(width)+'  '+safe(u.status).padEnd(8)+'  '+safe(u.method || (u.mfa?'On':'—')).padEnd(13)+'  '+(u.admin?'Administrator':'Member'))
      return
    }
    if (!['invite','cancel','disable','enable'].includes(action) || !email || rest.length) use()
    const result=await api('accounts/'+action,{email})
    if (v.json) return console.log(JSON.stringify(result))
    if (action==='invite') {
      console.log('Share this one-use code privately with '+safe(result.email)+'. It expires in 24 hours.')
      console.log('Choose Accept an invitation when connecting to '+server.origin+' or run '+launcher+' activate --server '+server.origin+'.')
      return console.log(safe(result.invitation))
    }
    return console.log(safe(result.email)+'  '+({cancel:'Invitation cancelled',disable:'Disabled',enable:'Enabled'})[action])
  }
  if (command==='access') {
    if (!['viewer','editor','editor-delete','none'].includes(email) || rest.length!==1 || !rest[0].includes('@')) use()
    const app=appId(action,true)
    const result=await api('console/apps/'+app+'/grants',{email:rest[0],role:email})
    return console.log(v.json ? JSON.stringify(result) : safe(result.email)+'  ·  '+app+'  ·  '+email)
  }
  if (command==='roles') {
    if (!action || (action==='list' && a.length===1)) {
      const roles=await api('roles')
      return console.log(v.json ? JSON.stringify(roles,null,2) :
        roles.map(r=>safe(r.name)+'  '+r.permissions.map(safe).join(', ')).join('\n'))
    }
    if (action==='create' && email && rest.length) {
      await api('roles',{name:email,permissions:rest})
    } else if (['assign','revoke'].includes(action) && email && rest.length===1) {
      await api('roles/'+action,{role:email,email:rest[0]})
    } else use()
    return console.log('Role updated · '+safe(email))
  }
  use()
}
