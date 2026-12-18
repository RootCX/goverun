import { setTimeout as sleep } from 'node:timers/promises'
import { coreOrigin, accessToken } from './remote.mjs'
import { safe } from './display.mjs'

const permissions = {
  ps:'admin:workloads.read', describe:'admin:workloads.read', access:'admin:workloads.access.read',
  audit:'admin:audit.read', logs:'admin:workloads.logs'
}

export async function companyView(url, command, app, options, filters) {
  const server = coreOrigin(url)
  const file = options['token-file']
  const endpoint = new URL('/api/v1/console/apps'+(app ? '/'+app+'/'+command : ''),server)
  if (filters) {
    for (const [k,v] of Object.entries(filters)) if (v) endpoint.searchParams.set(k,v)
  } else if (options.user) endpoint.searchParams.set('who',options.user)
  if (command === 'logs') {
    if (Number(options.tail)>1000) throw new Error('Choose a server log tail between 1 and 1000 lines.')
    endpoint.searchParams.set('count',options.tail ?? '80')
  }

  let first = true
  let previous = new Map()
  do {
    const token = accessToken(server,file)
    const response = await fetch(endpoint,{headers:{authorization:'Bearer '+token},
      redirect:'error',signal:AbortSignal.timeout(15000)}).catch(() => {
      throw new Error('Cannot reach Goverun at '+server.origin+'. Check the address and TLS certificate.')
    })
    if (!response.ok) {
      const hints = {
        401:'Sign in with goverun login --server '+server.origin,
        403:'Ask your administrator for '+permissions[command]+'.',
        404:'Check the app name and that Core supports the company CLI.',
        409:'Application logs are disabled on this server.',
        503:'Check Core readiness, the workload and Kubernetes API access.'
      }
      throw new Error(server.origin+' returned HTTP '+response.status+'. '+(hints[response.status] ?? 'Check the server version.'))
    }
    const result = await response.json().catch(() => null)
    const data = result?.data
    if (!data || (['ps','logs','audit'].includes(command) ? !Array.isArray(data) : data.app !== app))
      throw new Error('Invalid console response from Core. Check the server version.')
    if (command === 'audit' && data.some(e => e?.app_id !== app ||
        (filters.trace && e.trace !== filters.trace && e.parent_trace !== filters.trace)))
      throw new Error('Invalid audit response from Core.')
    if (first && !options.json && command !== 'logs')
      console.error(server.origin+(result.namespace ? '  ·  '+safe(result.namespace) : ''))
    if (command !== 'logs') return data

    // A bounded tail, not an audit stream. Overlapping polls can contain repeated lines.
    const seen = new Map()
    let overlap = false
    const output = []
    for (const line of data) {
      if (!Array.isArray(line) || line.length !== 3 || !line.every(s => typeof s === 'string'))
        throw new Error('Invalid log response from Core.')
      const key = JSON.stringify(line)
      const n = (seen.get(key) ?? 0)+1
      seen.set(key,n)
      if (n <= (previous.get(key) ?? 0)) overlap = true
      else output.push(line.map(safe).join('  '))
    }
    if (!first && data.length && !overlap) console.error('Log window changed. Some lines may be missing.')
    for (const line of output) console.log(line)
    previous = seen
    first = false
    if (options.follow) {
      await sleep(2000)
    }
  } while (options.follow)
}
