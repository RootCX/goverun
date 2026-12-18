import { createHash } from 'node:crypto'
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'

// Linux bind mounts retain the npm user's permissions. Stage only public code
// for the unprivileged containers. Never chmod the installation or user data.
export function mounts(runtime, home) {
  const files = [
    'docker/operator.ts', 'docker/web.ts', 'playground/core.ts', 'playground/server.ts',
    'playground/agent/agent.json', 'playground/agent/index.ts', 'playground/expenses/manifest.json',
  ].map(name => [name, readFileSync(join(runtime, name))])
  const digest = createHash('sha256')
  for (const [name, bytes] of files) digest.update(name).update(String(bytes.length)).update(bytes)
  const target = join(home, 'mounts-' + digest.digest('hex'))
  if (existsSync(target)) return target
  mkdirSync(home, { recursive: true, mode: 0o700 })
  const temp = mkdtempSync(join(home, '.mounts-'))
  try {
    for (const [name, bytes] of files) {
      const file = join(temp, name)
      mkdirSync(dirname(file), { recursive: true })
      writeFileSync(file, bytes, { flag: 'wx' })
      chmodSync(file, 0o444)
    }
    for (const dir of ['playground', 'playground/agent', 'playground/expenses'])
      chmodSync(join(temp, dir), 0o755)
    renameSync(temp, target)
  } catch (error) {
    rmSync(temp, { recursive: true, force: true })
    if (!['EEXIST', 'ENOTEMPTY'].includes(error.code) || !existsSync(target)) throw error
  }
  return target
}

// Docker Desktop may have exhausted its default address pools. Reserve small,
// stable subnets in a user-selected private range for a fresh Compose project.
export function localNetworks(home, app) {
  const prefix = process.env.GOVERUN_SUBNET_PREFIX
  if (!prefix) return
  if (!/^10\.(0|[1-9]\d{0,2})$/.test(prefix) || Number(prefix.split('.')[1]) > 255)
    throw new Error('Use an unallocated private subnet prefix such as 10.245.')
  const dir = join(home, '.goverun')
  mkdirSync(dir, {recursive:true, mode:0o700})
  const file = join(dir,'networks.json')
  const networks = existsSync(file) ? JSON.parse(readFileSync(file,'utf8')).networks : {}
  const names = ['default','database']
  if (app) names.push('net-' + app.replaceAll('_','-'))
  let index = Object.keys(networks).length
  if (index && networks.default.ipam.config[0].subnet !== prefix+'.0.0/24')
    throw new Error('Use the original subnet prefix for this local project.')
  for (const name of names) {
    if (Object.hasOwn(networks,name)) continue
    if (index >= 256) throw new Error('Local subnet range exhausted.')
    networks[name] = {ipam:{config:[{subnet:prefix+'.'+index+'.0/24'}]}}
    index++
  }
  const temp = file + '.' + process.pid
  writeFileSync(temp, JSON.stringify({networks}), {flag:'wx',mode:0o600})
  renameSync(temp,file)
}
