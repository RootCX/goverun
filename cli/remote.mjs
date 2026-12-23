import { auditList, launcher } from './display.mjs'
import { setTimeout as sleep } from 'node:timers/promises'
import { createHash, randomUUID } from 'node:crypto'
import { createServer } from 'node:http'
import { once } from 'node:events'
import { homedir } from 'node:os'
import { dirname, join } from 'node:path'
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs'

const uuid = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/
const positiveInt = value => /^[1-9]\d{0,18}$/.test(value) && BigInt(value) <= 9223372036854775807n

export function sessionFile(server) {
  const name = createHash('sha256').update(server.origin).digest('hex')
  return join(process.env.GOVERUN_HOME || join(homedir(), '.goverun'), 'sessions', name)
}

export function saveSession(server,accessToken) {
  if (!accessToken || typeof accessToken !== 'string') throw new Error('Missing access token.')
  const file = sessionFile(server)
  mkdirSync(dirname(file), {recursive:true, mode:0o700})
  const tmp = file + '.' + randomUUID()
  writeFileSync(tmp, accessToken, {mode:0o600, flag:'wx'})
  renameSync(tmp, file)
  return file
}

function credentials(server, file) {
  if (file) return readFileSync(file, 'utf8')
  if (process.env.GOVERUN_TOKEN) return process.env.GOVERUN_TOKEN
  const path = sessionFile(server)
  if (existsSync(path)) return readFileSync(path, 'utf8')
  throw new Error('Sign in with goverun login --server ' + server.origin)
}

async function login(server, options) {
  const provider = options.provider || 'rootcx'
  if (!/^[a-zA-Z0-9_-]+$/.test(provider)) throw new Error('Invalid OIDC provider.')
  const path = '/callback/' + randomUUID()
  const listener = createServer()
  listener.listen(0, '127.0.0.1')
  await once(listener, 'listening')
  const host = '127.0.0.1:' + listener.address().port
  const authorize = new URL('/api/v1/auth/oidc/' + provider + '/authorize', server)
  authorize.searchParams.set('redirect_uri', 'http://' + host + path)
  authorize.searchParams.set('token_delivery', 'nonce')
  let timer
  try {
    const nonce = await new Promise((resolve, reject) => {
      timer = setTimeout(() => reject(new Error('Sign-in timed out.')), 120000)
      listener.on('request', (req, res) => {
        res.setHeader('Referrer-Policy', 'no-referrer')
        res.setHeader('Cache-Control', 'no-store')
        res.setHeader('Connection', 'close')
        const [target, search] = req.url.split('?')
        const value = new URLSearchParams(search).get('auth_nonce')
        if (req.method !== 'GET' || req.headers.host !== host || target !== path || !value)
          return res.writeHead(400).end('Invalid callback.')
        res.end('Return to the terminal to check sign-in.')
        resolve(value)
      })
      console.error('Open this link to sign in within two minutes:\n' + authorize.href)
    })
    const response = await fetch(new URL('/api/v1/auth/nonce-exchange', server), {
      method: 'POST', redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: { 'content-type': 'application/json' }, body: JSON.stringify({nonce})
    })
    if (!response.ok) throw new Error('Sign-in failed with HTTP ' + response.status)
    const {accessToken} = await response.json()
    const file = saveSession(server,accessToken)
    console.error('Signed in to ' + server.origin)
    console.log(file)
  } finally {
    clearTimeout(timer)
    listener.close()
    listener.closeAllConnections()
  }
}

export function customerId(value) {
  if (!positiveInt(value))
    throw new Error('Supply a positive integer customer ID within PostgreSQL bigint range.')
  return value
}

export function batch(file) {
  const bytes = readFileSync(file)
  if (bytes.length > 1024*1024) throw new Error('Use a batch up to 1 MiB.')
  let data
  try { data = JSON.parse(bytes) } catch { throw new Error('Invalid adoption JSON.') }
  if (!data || typeof data.table !== 'string' || !/^[a-z][a-z0-9_]{0,62}$/.test(data.table) || !Array.isArray(data.rows) ||
      !data.rows.length || data.rows.length > 500 || Object.keys(data).length !== 2 ||
      data.rows.some(row => !row || typeof row !== 'object' || Array.isArray(row)))
    throw new Error('Use a table and 1 to 500 row objects.')
  return {bytes, summary: {table:data.table, rows:data.rows.length, sha256:createHash('sha256').update(bytes).digest('hex')}}
}

function adoption(file, tables) {
  const {bytes, summary} = batch(file)
  const table = tables?.[summary.table]
  if (table?.scope === 'mapped' && Object.values(tables).some(t => t.provision))
    throw new Error('Automatic profiles cannot import mapped rows. Use manual identity links for existing data.')
  if (table?.scope === 'shared' || (table?.scope === 'mapped' && table.owner === 'id')) return summary
  if (!table?.insert?.length || !['user','mapped'].includes(table.scope ?? 'user'))
    throw new Error('Adopt only insertable user or mapped rows, a shared catalog or a mapped identity table owned by id.')
  if (table.scope === 'mapped') {
    // Validate the original JSON integer token before JS rounding can change a bigint.
    const {rows} = JSON.parse(bytes, (key, value, context) =>
      key === table.owner && typeof value === 'number' && positiveInt(context.source) ? BigInt(context.source) : value)
    if (!table.insert.includes(table.owner) || rows.some(row => typeof row[table.owner] !== 'bigint'))
      throw new Error('Include ' + table.owner + ' in insert and supply a positive JSON integer linked in Core for each row.')
  }
  return summary
}

export function printLink(result, app, loopback) {
  const link = typeof result?.url === 'string' && URL.canParse(result.url) && new URL(result.url)
  const label = app.replaceAll('_','-')
  const local = link && loopback && link.protocol === 'http:' && link.hostname === label + '.localhost' && Number(link.port) > 0
  if (!link || link.href !== result.url || link.username || link.password || link.search ||
      link.pathname !== '/.goverun/login' || !/^#[\w-]{43}$/.test(link.hash) ||
      !(local || (link.protocol === 'https:' && link.hostname.startsWith(label + '.') &&
        !link.hostname.endsWith('.localhost'))))
    throw new Error('Invalid app sign-in link from Core.')
  console.error('Open this one-time link privately within 90 seconds.')
  console.log(link.href)
}

function scalars(row, keys) {
  return Object.fromEntries(keys.filter(k => ['string','boolean','number'].includes(typeof row?.[k])).map(k => [k,row[k]]))
}

async function audit(send, app, {trace, after, json}) {
  const limit = 100
  const query = new URLSearchParams({app_id:app, limit:String(limit + 1)})
  if (trace !== undefined) {
    if (!uuid.test(trace)) throw new Error('Supply a UUID with --trace.')
    query.set('trace', trace)
  }
  if (after !== undefined) {
    if (!positiveInt(after)) throw new Error('Supply a positive event ID with --after.')
    query.set('after', after)
  }
  const events = await send('?' + query)
  if (!Array.isArray(events) || events.some(e => e?.app_id !== app || !positiveInt(e.id) ||
      (trace && e.trace !== trace && e.parent_trace !== trace))) throw new Error('Invalid audit response from Core.')
  // Keep the full authority snapshot, role changes and record contents off the terminal.
  const page = events.slice(0,limit).map(e => ({
    ...scalars(e,['id','at','app_id','kind','action','trace','parent_trace','actor','subject','delegator',
      'permission','allowed','installation','revision','plan','authority_sha256']),
    details:{
      ...scalars(e.details,['verb','status','outcome','table','record_id','request_id','audit_id','action','user','operation']),
      ...Object.fromEntries(['sha256','policy_sha256'].filter(k => /^[a-f0-9]{64}$/.test(e.details?.[k]))
        .map(k => [k,e.details[k]])),
      ...(Array.isArray(e.details?.fields) && e.details.fields.length <= 32 &&
        e.details.fields.every(k => typeof k === 'string' && /^[a-zA-Z][a-zA-Z0-9_]{0,62}$/.test(k))
        ? {fields:e.details.fields} : {})
    }
  }))
  if (json || !process.stdout.isTTY) console.log(JSON.stringify(page,null,2))
  else auditList(app,page,{remote:true})
  if (events.length > page.length) console.error('More events available. Repeat with --after ' + page.at(-1).id)
}

export function coreOrigin(value) {
  if (!URL.canParse(value)) throw new Error('Specify your Goverun server URL.')
  const server = new URL(value)
  const loopback = ['127.0.0.1', '[::1]'].includes(server.hostname)
  if ((server.protocol !== 'https:' && !(loopback && server.protocol === 'http:')) ||
      server.username || server.password || server.pathname !== '/' || server.search || server.hash)
    throw new Error('Use an HTTPS Core origin. HTTP is allowed only on loopback.')
  return server
}

export function accessToken(server, file) {
  if (!file && process.env.GOVERUN_TOKEN && process.env.GOVERUN_SERVER !== undefined &&
      coreOrigin(process.env.GOVERUN_SERVER).origin !== server.origin)
    throw new Error('GOVERUN_TOKEN belongs to another server. Use a token file for this server.')
  const token = credentials(server, file).trim()
  if (!/^[!-~]+$/.test(token)) throw new Error('Provide a Goverun access token via GOVERUN_TOKEN or --token-file.')
  return token
}

export async function remote(command, app, options, args) {
  const server = coreOrigin(options.server)
  const loopback = ['127.0.0.1', '[::1]'].includes(server.hostname)
  if (command === 'login' && !app) return login(server, options)
  const token = accessToken(server, options['token-file'])
  const privateReply = command === 'login' || command === 'audit'
  const suffix = {login:'/web-session', action:'/actions'}[command] ?? '/deployments'
  const endpoint = server.origin + '/api/v1/' + (command === 'audit' ? 'audit/evidence' : 'apps/' + app + suffix)
  async function send(path, body) {
    const response = await fetch(endpoint + path, {
      method: body ? 'POST' : 'GET', body: Buffer.isBuffer(body) ? body : body && JSON.stringify(body),
      redirect: 'error', signal: AbortSignal.timeout(path.startsWith('/builds/') && body ? 65000 : 15000),
      headers: { authorization: 'Bearer ' + token, 'content-type': 'application/json' }
    })
    if (command === 'action') {
      const trace = response.headers.get('x-rootcx-trace')
      if (uuid.test(trace)) console.error('Core trace ' + trace)
    }
    if (!response.ok) {
      if (privateReply) {
        const permission = command === 'audit' ? 'admin:audit.read' : 'app:' + app + ':invoke'
        const hints = {401:'. Sign in with goverun login --server ' + server.origin,403:'. Check access to ' + permission}
        throw new Error('Core request returned HTTP ' + response.status + (hints[response.status] ?? ''))
      }
      if (command==='deploy' && options.source && body && path.startsWith('/builds/')) {
        if (response.status===403)
          throw new Error('Deployment denied (HTTP 403). Ask your administrator to check deployment access for '+app+' on '+server.origin+'.')
        if (response.status===404)
          throw new Error('Source builds are unavailable. Ask your platform team to enable builds on this server.')
        if ([502,504].includes(response.status))
          throw new Error('Upload unconfirmed (HTTP '+response.status+'). Share the request ID above with your platform team to check the ingress and deployment access before retrying.')
      }
      if (command === 'deploy' && response.status === 401)
        throw new Error('Sign in again with goverun login --server ' + server.origin)
      const details = await response.json().catch(() => ({}))
      throw new Error('Core request returned HTTP ' + response.status + (details.error ? ' · ' + details.error : ''))
    }
    if (privateReply) {
      // Parse errors may quote a credential. Preserve bigint cursors without echoing raw responses.
      try {
        return JSON.parse(await response.text(), (key,value,context) =>
          typeof value === 'number' && !Number.isSafeInteger(value) ? context.source : value)
      } catch {
        throw new Error('Invalid response from Core.')
      }
    }
    // Approved records can include decimal and bigint values outside JS precision.
    return command === 'action' ? response.text() : response.json()
  }
  if (command === 'login') return printLink(await send('',{}), app, loopback)
  if (command === 'audit') return audit(send, app, options)
  let result
  if (command === 'action') {
    const recordId = options.record, requestId = options['request-id']?.toLowerCase()
    if (args.length !== 1 || !/^[a-z][a-z0-9_]{0,62}$/.test(args[0]))
      throw new Error('Supply one approved action name using lowercase letters, digits and underscores.')
    if (!uuid.test(requestId) || requestId === '00000000-0000-0000-0000-000000000000')
      throw new Error('Supply a non-nil UUID with --request-id.')
    if (!uuid.test(recordId) && !positiveInt(recordId))
      throw new Error('Supply a canonical UUID or positive integer with --record.')
    try {
      console.log(await send('/'+args[0],{recordId,requestId}))
    } catch (error) {
      throw new Error(error.message + '. Check the audit trail for request ' + requestId + ' before trying again.')
    }
    return
  } else if (command === 'deploy' && !args.length) {
    const requestId = options['request-id'] || randomUUID()
    if (options.source && (!uuid.test(requestId) || requestId === '00000000-0000-0000-0000-000000000000'))
      throw new Error('Supply a non-nil UUID with --request-id.')
    console.error('Request ID ' + requestId)
    let buildId
    if (options.source) {
      const hash = createHash('sha256').update(options.source).digest('hex')
      const submitted = await send('/builds/'+requestId, options.source)
      buildId = submitted.id
      if (!uuid.test(buildId) || submitted.sha256 !== hash) throw new Error('Build context mismatch.')
      console.error('Build ' + buildId)
      const deadline = Date.now()+900000
      let previous
      for (;;) {
        const job = await send('/builds/'+buildId)
        if (job.id !== buildId || job.sha256 !== hash) throw new Error('Build context mismatch.')
        if (job.state === 'ready') {
          if (!/^sha256:[a-f0-9]{64}$/.test(job.digest)) throw new Error('Missing image digest.')
          options.image = job.digest
          console.error('Built ' + job.digest)
          break
        }
        if (!['queued','building'].includes(job.state) || Date.now()>deadline)
          throw new Error('Build did not complete. Ask your platform team to check build '+buildId+'.')
        if (previous !== job.state) console.error(job.state==='queued' ? 'Waiting for a build worker…' : 'Building on Goverun…')
        previous = job.state
        await sleep(2000)
      }
    }
    const digest = options.image?.match(/^(?:[a-z0-9._:/-]+@)?(sha256:[a-f0-9]{64})$/)?.[1]
    if (!digest) throw new Error('Use --image with an immutable sha256 digest.')
    if (options.adoption !== undefined) options.contract.adoption = adoption(options.adoption, options.contract?.tables)
    result = await send('', { digest, requestId, buildId, contract: options.contract })
    if (result.plan) console.log('Review plan ' + result.plan)
  } else if (['link-user','unlink-user'].includes(command)) {
    if (args.length !== 2 || !uuid.test(args[0]))
      throw new Error('Supply the verified Goverun user UUID and customer ID.')
    if (!/^[0-9a-f]{64}$/.test(options.plan ?? '')) throw new Error('Supply --plan with the active reviewed plan hash.')
    console.log(JSON.stringify(await send('/identities', {
      action:command === 'link-user' ? 'link' : 'unlink', plan:options.plan, user:args[0], customerId:customerId(args[1])
    })))
    return
  } else if (command === 'import' && args.length === 2 && /^[a-f0-9-]{36}$/.test(args[0])) {
    const {bytes, summary} = batch(args[1])
    const plan = await send('/' + args[0] + '/import')
    if (plan.sha256 !== summary.sha256 || plan.table !== summary.table || plan.rows !== summary.rows)
      throw new Error('The local batch does not match this approved release.')
    console.log(JSON.stringify(await send('/' + args[0] + '/import', bytes)))
    return
  } else if (['review','approve','reject'].includes(command) && args.length === 1 && /^[a-f0-9-]{36}$/.test(args[0])) {
    const path = '/' + args[0] + '/review'
    const decision = command !== 'review'
    if (decision && !/^[0-9a-f]{64}$/.test(options.plan ?? '')) throw new Error('Supply the exact --plan hash returned by review.')
    const result = await send(path, decision ? {plan:options.plan, approve:command === 'approve'} : undefined)
    console.log(JSON.stringify(result,null,2))
    return
  } else if (command === 'status' && args.length === 1 && /^[a-f0-9-]{36}$/.test(args[0])) {
    result = await send('/' + args[0])
  } else throw new Error('Use deploy --image or status <deployment-id>.')
  const deadline = Date.now() + 1200000
  console.log(result.id, result.state)
  if (command==='deploy' && options.source && uuid.test(result.id))
    console.error('Track this deployment with '+launcher+' status '+result.id+' --server '+server.origin+' --app '+app)
  if (options.wait && result.state === 'pending')
    console.error(options.contract ? 'Waiting for independent review and rollout.' : 'Waiting for the operator to apply the approved image.')
  while (options.wait && ['pending','applying'].includes(result.state)) {
    if (Date.now() >= deadline) throw new Error('Still waiting. Check the deployment ID with goverun status.')
    await sleep(3000)
    const previous = result.state
    result = await send('/' + result.id)
    if (result.state !== previous) console.log(result.id, result.state)
  }
  if (command === 'deploy' && result.state === 'failed')
    console.error('Deployment failed. Share the deployment ID above with your platform team to check approval and rollout.')
  if (command === 'deploy' && result.state === 'denied')
    console.error('Ask your platform team to check the approved image digest and your deployment permission.')
  if (['denied','failed','expired'].includes(result.state)) process.exitCode = 1
}
