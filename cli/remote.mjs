import { setTimeout as sleep } from 'node:timers/promises'
import { createHash, randomUUID } from 'node:crypto'
import { createServer } from 'node:http'
import { once } from 'node:events'
import { homedir } from 'node:os'
import { dirname, join } from 'node:path'
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs'

function sessionFile(server) {
  const name = createHash('sha256').update(server.origin).digest('hex')
  return join(process.env.GOVERUN_HOME || join(homedir(), '.goverun'), 'sessions', name)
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
    if (!accessToken || typeof accessToken !== 'string') throw new Error('Missing access token.')
    const file = sessionFile(server)
    mkdirSync(dirname(file), {recursive:true, mode:0o700})
    const tmp = file + '.' + randomUUID()
    writeFileSync(tmp, accessToken, {mode:0o600, flag:'wx'})
    renameSync(tmp, file)
    console.error('Signed in to ' + server.origin)
    console.log(file)
  } finally {
    clearTimeout(timer)
    listener.close()
    listener.closeAllConnections()
  }
}

function batch(file) {
  const bytes = readFileSync(file)
  if (bytes.length > 1024*1024) throw new Error('Use a batch up to 1 MiB.')
  let data
  try { data = JSON.parse(bytes) } catch { throw new Error('Invalid adoption JSON.') }
  if (!data || typeof data.table !== 'string' || !Array.isArray(data.rows) ||
      !data.rows.length || data.rows.length > 500 || Object.keys(data).length !== 2)
    throw new Error('Use a table and 1 to 500 rows.')
  return {bytes, summary: {table:data.table, rows:data.rows.length, sha256:createHash('sha256').update(bytes).digest('hex')}}
}

export async function remote(command, app, options, args) {
  const server = new URL(options.server)
  const loopback = ['127.0.0.1', '[::1]'].includes(server.hostname)
  if ((server.protocol !== 'https:' && !(loopback && server.protocol === 'http:')) ||
      server.username || server.password || server.pathname !== '/' || server.search || server.hash)
    throw new Error('Use an HTTPS Core origin. HTTP is allowed only on loopback.')
  if (command === 'login' && !args.length) return login(server, options)
  const token = credentials(server, options['token-file']).trim()
  if (!token) throw new Error('Provide a Goverun access token via GOVERUN_TOKEN or --token-file.')
  const endpoint = server.origin + '/api/v1/apps/' + app + '/deployments'
  async function send(path, body) {
    const response = await fetch(endpoint + path, {
      method: body ? 'POST' : 'GET', body: Buffer.isBuffer(body) ? body : body && JSON.stringify(body),
      redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: { authorization: 'Bearer ' + token, 'content-type': 'application/json' }
    })
    if (!response.ok) {
      const details = await response.json().catch(() => ({}))
      throw new Error('Deployment request returned HTTP ' + response.status + (details.error ? ' · ' + details.error : ''))
    }
    return response.json()
  }
  let result
  if (command === 'deploy' && !args.length) {
    const digest = options.image?.match(/^(?:[a-z0-9._:/-]+@)?(sha256:[a-f0-9]{64})$/)?.[1]
    if (!digest) throw new Error('Use --image with an immutable sha256 digest.')
    if (options.adoption !== undefined) {
      const {summary} = batch(options.adoption)
      if (!options.contract?.tables?.[summary.table]?.insert?.length) throw new Error('Expected an insertable governed table.')
      options.contract.adoption = summary
    }
    const requestId = options['request-id'] || randomUUID()
    console.error('Request ID ' + requestId)
    result = await send('', { digest, requestId, contract: options.contract })
    if (result.plan) console.log('Review plan ' + result.plan)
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
  while (options.wait && ['pending','applying'].includes(result.state)) {
    if (Date.now() >= deadline) throw new Error('Still waiting. Check the deployment ID with goverun status.')
    await sleep(3000)
    const previous = result.state
    result = await send('/' + result.id)
    if (result.state !== previous) console.log(result.id, result.state)
  }
  if (['denied','failed','expired'].includes(result.state)) process.exitCode = 1
}
