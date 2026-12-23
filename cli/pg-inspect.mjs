// Private one-shot reader for direct development URLs. The parent supplies only
// the URL and schema on stdin, and accepts only catalog metadata on stdout.
import { readFileSync, statSync } from 'node:fs'
import { verifyWindowsAccess, windows } from './platform.mjs'
import pg from 'pg'
import { beginInspection, catalog } from './schema.mjs'

const allowed = new Set(['sslmode','sslrootcert','sslcert','sslkey','channel_binding'])

function connection(url) {
  const source = new URL(url)
  const host = source.hostname.replace(/^\[|\]$/g,'').toLowerCase()
  const user = decodeURIComponent(source.username)
  const password = decodeURIComponent(source.password)
  const database = decodeURIComponent(source.pathname.slice(1))
  const port = Number(source.port || 5432)
  if (!['postgres:','postgresql:'].includes(source.protocol) || !host || !user || !database ||
      source.hash || !port || source.pathname.slice(1).includes('/') ||
      [user,password,database,host].some(v=>v.includes('\0'))) process.exit(2)

  const params = source.searchParams
  for (const [key,value] of params) {
    if (!allowed.has(key) || !value || params.getAll(key).length!==1) process.exit(2)
  }
  const binding = params.get('channel_binding') ?? 'prefer'
  // pg can negotiate PLUS when offered, but has no strict require switch.
  if (binding==='require') process.exit(3)
  if (!['prefer','disable'].includes(binding)) process.exit(2)
  const local = ['127.0.0.1','::1','localhost'].includes(host)
  const mode = params.get('sslmode') ?? 'prefer'
  if (!['disable','allow','prefer','require','verify-ca','verify-full'].includes(mode)) process.exit(2)
  if (mode==='disable' && !local) process.exit(4)

  const ca = params.get('sslrootcert')
  const cert = params.get('sslcert')
  const key = params.get('sslkey')
  if (!!cert !== !!key || (mode==='disable' && (ca || cert))) process.exit(2)
  const ssl = mode==='disable' ? false : {rejectUnauthorized:true}
  if (ca && ca!=='system') ssl.ca = readFileSync(ca)
  if (key) {
    const stat = statSync(key)
    verifyWindowsAccess(key,true)
    if (!stat.isFile() || (!windows && (stat.mode & (stat.uid===0 ? 0o037 : 0o077)))) process.exit(2)
    ssl.cert = readFileSync(cert)
    ssl.key = readFileSync(key)
  }
  return {
    // Don't read ~/.pgpass when a URL doesn't specify a password.
    config:{host,port,user,database,password:()=>password,ssl,enableChannelBinding:binding==='prefer',
      connectionTimeoutMillis:5000,application_name:'goverun-inspect'},
    allowPlain:local && !ca && !cert && ['prefer','allow'].includes(mode)
  }
}

async function inspect({config,allowPlain},schema) {
  const client = new pg.Client(config)
  // Never relay a server-provided error or notice to the calling terminal.
  client.on('error',()=>process.exit(1))
  try {
    try {
      await client.connect()
    } catch (error) {
      // Only a local server's explicit SSL refusal during negotiation permits
      // plaintext. Never retry server, authentication or certificate errors.
      if (!allowPlain || error.constructor!==Error || error.code!==undefined ||
          error.message!=='The server does not support SSL connections') throw error
      return inspect({config:{...config,ssl:false}},schema)
    }
    await client.query(beginInspection)
    const result = await client.query({text:catalog,values:[schema],rowMode:'array'})
    await client.query('COMMIT')
    if (result.rows.length!==1) process.exit(1)
    return result.rows[0][0]
  } finally {
    await client.end()
  }
}

async function main() {
  const {url,schema} = JSON.parse(readFileSync(0,'utf8'))
  let options
  try { options = connection(url) } catch { process.exit(2) }
  return inspect(options,schema)
}

main().then(data=>process.stdout.write(JSON.stringify(data))).catch(()=>{process.exitCode=1})
