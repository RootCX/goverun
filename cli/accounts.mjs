import { createHash, randomBytes } from 'node:crypto'
import { existsSync, mkdirSync, readdirSync, readFileSync, unlinkSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { createInterface } from 'node:readline/promises'
import { Writable } from 'node:stream'
import { parseArgs } from 'node:util'
import { accessToken, coreOrigin, remote, saveSession, sessionFile } from './remote.mjs'
import { safe } from './display.mjs'

export function localOrigin() {
  const port = process.env.GOVERUN_CORE_PORT ?? '9100'
  if (!/^[1-9]\d{0,4}$/.test(port) || Number(port)>65535) throw new Error('Invalid local Core port.')
  return 'http://127.0.0.1:'+port
}

export const accountFile = home => join(home,'.goverun','accounts.json')
const setupKey = home => join(home,'.goverun','bootstrap.key')

// Docker can replace Core during deployment. Its signing and encryption
// keys must survive recreation and must never be mounted into an app.
export function prepareAccounts(home) {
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
  writeFileSync(path,JSON.stringify({services:{
    core:{environment:env},postgres:{environment:{POSTGRES_PASSWORD:password}},
    operator:{environment:{LOCAL_DATABASE_URL:database}}
  }}),{flag:'wx',mode:0o600})
}

async function request(server,path,body,options) {
  const headers = {'content-type':'application/json'}
  if (options) headers.authorization='Bearer '+accessToken(server,options['token-file'])
  const response = await fetch(new URL('/api/v1/'+path,server),{
    method:body ? 'POST' : 'GET',body:body && JSON.stringify(body),headers,
    redirect:'error',signal:AbortSignal.timeout(20000)
  }).catch(()=>{throw new Error('Cannot reach Goverun at '+server.origin+'. Check the address and TLS certificate.')})
  if (!response.ok) {
    const hints={
      400:path.endsWith('/grants') ? 'Check the app policy. Deletion requires explicit permission on a private table.' :
        'Check the email, password length and supplied fields.',
      401:options ? 'Sign in again with goverun login.' : 'Check your credentials and use a fresh authenticator code. After five failures wait five minutes.',
      403:'Your account cannot perform this action.',
      404:'Account, application or feature not found. Check the server and invitation status.',
      409:path.endsWith('/grants') ? 'Check the active data policy and other roles that grant access.' :
        'Check the organization, existing account or administrator role.',
      503:'Core is busy or unavailable. Try again.'
    }
    throw new Error('HTTP '+response.status+' · '+(hints[response.status] ?? 'Check Core status.'))
  }
  return response.json().catch(()=>{throw new Error('Invalid reply from Core.')})
}

function base32(bytes) {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'
  let out='',bits=0,value=0
  for (const byte of bytes) {
    value=(value<<8)|byte
    bits+=8
    while (bits>=5) { bits-=5; out+=alphabet[(value>>>bits)&31] }
  }
  return out
}

async function credentials(action,token,lost) {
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
    process.stderr.write(message+'  ')
    hidden=secret
    const text=await rl.question('')
    hidden=false
    if (secret) process.stderr.write('\n')
    return secret ? text : text.trim()
  }
  try {
    const data={}
    if (action==='bootstrap') data.organization=await ask('Organization')
    data.email=await ask(action==='bootstrap' ? 'Administrator email' : 'Email')
    if (action==='login') return {...data,password:await ask('Password',true),code:await ask('Authenticator code',true)}
    if (action==='recover') {
      data.recovery=await ask('Recovery code',true)
      if (lost) data.currentPassword=await ask('Current password',true)
      else data.currentCode=await ask('Current authenticator code',true)
    } else data.token=token ?? await ask(action==='bootstrap' ? 'Installation key' : 'Invitation code',true)
    data.password=await ask('New password (15 characters minimum)',true)
    if ([...data.password].length<15 || Buffer.byteLength(data.password)>512)
      throw new Error('Use 15 or more characters, up to 512 bytes.')
    if (data.password!==await ask('Confirm password',true)) throw new Error('Passwords do not match.')
    const key=randomBytes(20)
    data.seed=key.toString('hex')
    process.stderr.write('\nAdd Goverun to your authenticator. Choose a time-based code and enter this private setup key.\n'+base32(key)+'\n\n')
    data.code=await ask('New authenticator code',true)
    return data
  } finally {rl.close()}
}

async function signIn(server,action,v,token) {
  let data
  if (v.stdin) {
    try {data=JSON.parse(readFileSync(0,'utf8'))} catch {throw new Error('Expected credentials as JSON on standard input.')}
    if (token) data.token=token
  } else data=await credentials(action,token,v['lost-authenticator'])
  const result=await request(server,'auth/native/'+action,data)
  const file=saveSession(server,result.accessToken)
  if (v.stdin) console.log(JSON.stringify({email:result.email,recovery:result.recovery,session:file}))
  else {
    console.error('Signed in as '+safe(result.email)+' on '+server.origin)
    if (result.recovery) console.error('\nSave this one-time recovery code in a password manager.\n'+safe(result.recovery)+'\n')
    if (action==='login') console.log(file)
  }
}

export async function initialize(home,stdin) {
  const server=coreOrigin(localOrigin())
  const status=await request(server,'auth/native/status')
  const path=setupKey(home)
  if (status.initialized===false) {
    if (!existsSync(path)) throw new Error('The local setup key is missing. Restore your original Goverun profile.')
    await signIn(server,'bootstrap',{stdin},readFileSync(path,'utf8'))
  } else if (status.initialized!==true) throw new Error('Could not confirm the organization on this server.')
  if (existsSync(path)) unlinkSync(path)
  if (!stdin && status.initialized) console.log('Run goverun whoami to check your session or goverun login to sign in.')
}

export async function localAdministrator() {
  const server=coreOrigin(localOrigin())
  if (process.env.GOVERUN_TOKEN) throw new Error('Unset GOVERUN_TOKEN and sign in locally with goverun login.')
  await request(server,'accounts',undefined,{})
  return sessionFile(server)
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

export async function accountCommand(command,args,appId) {
  const string={type:'string'},flag={type:'boolean'}
  const {values:v,positionals:a}=parseArgs({args,allowPositionals:true,options:{
    server:string,'token-file':string,stdin:flag,'lost-authenticator':flag,json:flag,provider:string
  }})
  const server=coreOrigin(v.server ?? process.env.GOVERUN_SERVER ?? localOrigin())
  if (v.provider && command!=='login') throw new Error('Use --provider with goverun login.')
  const [action,email,...rest]=a
  const use=()=>{throw new Error('Check goverun '+command+' --help.')}
  if (v.stdin && !['setup','activate','login','recover'].includes(command)) use()
  if (v['lost-authenticator'] && command!=='recover') use()
  if (command==='login' && action) {
    if (a.length!==1 || v.stdin || v.provider) use()
    return remote('login',appId(action,true),{...v,server:server.origin},[])
  }
  if (['setup','activate','login','recover'].includes(command)) {
    if (a.length || v['token-file']) use()
    if (command==='login' && !(await request(server,'auth/mode')).native) {
      if (v.stdin) throw new Error('Password sign-in is unavailable on this server.')
      return remote('login',null,{...v,server:server.origin},[])
    }
    return signIn(server,command==='setup' ? 'bootstrap' : command,v)
  }
  const api=(path,body)=>request(server,path,body,v)
  if (command==='logout' || command==='whoami') {
    if (a.length) use()
    if (command==='whoami') {
      const me=await api('auth/me')
      return console.log(v.json ? JSON.stringify(me) : safe(me.email)+'  '+server.origin)
    }
    if (v['token-file'] || process.env.GOVERUN_TOKEN) throw new Error('Use the saved CLI session for logout.')
    await api('auth/native/logout',{})
    unlinkSync(sessionFile(server))
    return console.log('Signed out of all native sessions.')
  }
  if (command==='users') {
    if (action==='audit' && a.length===1) {
      const events=await api('accounts/audit')
      if (v.json) return console.log(JSON.stringify(events,null,2))
      console.log('Recent account activity · '+events.length+' events')
      for (const e of events) {
        const scope=e.app ? '  '+safe(e.app)+'  '+safe(e.role) : ''
        console.log(safe(e.at).slice(0,19)+'Z  '+(e.allowed?'Allowed':'Denied ')+'  '+safe(e.action).padEnd(10)+'  '+
          safe(e.actor ?? 'Unverified')+' → '+safe(e.account)+scope)
      }
      return
    }
    if (!action || (action==='list' && a.length===1)) {
      const {organization,users}=await api('accounts')
      if (v.json) return console.log(JSON.stringify({organization,users},null,2))
      console.log(safe(organization)+'  ·  '+users.length+' accounts')
      const width=users.reduce((n,u)=>Math.max(n,safe(u.email).length),5)
      console.log('EMAIL'.padEnd(width)+'  STATUS    MFA  ROLE')
      for (const u of users)
        console.log(safe(u.email).padEnd(width)+'  '+safe(u.status).padEnd(8)+'  '+(u.mfa?'On ':'—  ')+'  '+(u.admin?'Administrator':'Member'))
      return
    }
    if (!['invite','cancel','disable','enable'].includes(action) || !email || rest.length) use()
    const result=await api('accounts/'+action,{email})
    if (v.json) return console.log(JSON.stringify(result))
    if (action==='invite') {
      console.log('Share this one-use code privately with '+safe(result.email)+'. It expires in 24 hours.')
      console.log('Run goverun activate --server '+server.origin+' and enter the code when prompted.')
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
      const users=await api('users')
      const user=users.find(u=>u.email===rest[0].toLowerCase())
      if (!user) throw new Error('No matching account.')
      await api('roles/'+action,{role:email,userId:user.id})
    } else use()
    return console.log('Role updated · '+safe(email))
  }
  use()
}
