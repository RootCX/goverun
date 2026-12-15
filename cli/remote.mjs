import { randomUUID } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { setTimeout as sleep } from 'node:timers/promises'

export async function remote(command, app, options, args) {
  const server = new URL(options.server)
  const loopback = ['127.0.0.1', '[::1]'].includes(server.hostname)
  if ((server.protocol !== 'https:' && !(loopback && server.protocol === 'http:')) ||
      server.username || server.password || server.pathname !== '/' || server.search || server.hash)
    throw new Error('Use an HTTPS Core origin. HTTP is allowed only on loopback.')
  const token = (options['token-file'] ? readFileSync(options['token-file'], 'utf8') : process.env.GOVERUN_TOKEN)?.trim()
  if (!token) throw new Error('Provide a Goverun access token via GOVERUN_TOKEN or --token-file.')
  const endpoint = server.origin + '/api/v1/apps/' + app + '/deployments'
  async function send(path, body) {
    const response = await fetch(endpoint + path, {
      method: body ? 'POST' : 'GET', body: body && JSON.stringify(body),
      redirect: 'error', signal: AbortSignal.timeout(15000),
      headers: { authorization: 'Bearer ' + token, 'content-type': 'application/json' }
    })
    if (!response.ok) throw new Error('Deployment request returned HTTP ' + response.status)
    return response.json()
  }
  let result
  if (command === 'deploy' && !args.length) {
    const digest = options.image?.match(/^(?:[a-z0-9._:/-]+@)?(sha256:[a-f0-9]{64})$/)?.[1]
    if (!digest) throw new Error('Use --image with an immutable sha256 digest.')
    const requestId = options['request-id'] || randomUUID()
    console.error('Request ID ' + requestId)
    result = await send('', { digest, requestId })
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
