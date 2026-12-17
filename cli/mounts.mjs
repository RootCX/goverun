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
