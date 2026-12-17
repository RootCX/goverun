import { createHash, randomUUID } from 'node:crypto'
import { existsSync, lstatSync, mkdirSync, readFileSync, realpathSync, renameSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve, sep } from 'node:path'

// Development credentials are machine-local and never part of a build context.
function location(project, app, create) {
  const root = realpathSync(project)
  const dir = resolve(process.env.GOVERUN_HOME || join(homedir(), '.goverun'), 'sources')
  if (dir === root || dir.startsWith(root + sep)) throw new Error('Keep GOVERUN_HOME outside the application directory.')
  if (create) mkdirSync(dir, {recursive:true, mode:0o700})
  if (!existsSync(dir)) return null
  const path = realpathSync(dir)
  if (path === root || path.startsWith(root + sep)) throw new Error('Keep GOVERUN_HOME outside the application directory.')
  const id = createHash('sha256').update(JSON.stringify([root, app])).digest('hex')
  return join(path, id)
}

export function linkCandidate(value = process.env.GOVERUN_DEV_DATABASE_URL) {
  let url
  try { url = new URL(value) } catch {}
  if (!url || !['postgres:', 'postgresql:'].includes(url.protocol) || !['127.0.0.1', '[::1]'].includes(url.hostname))
    throw new Error('Only link a development server on 127.0.0.1 or [::1]. For other hosts use GOVERUN_DEV_DATABASE_URL without --link.')
  return value
}

export function linkSource(project, app, url) {
  const file = location(project, app, true)
  const temporary = file + '.' + randomUUID()
  writeFileSync(temporary, linkCandidate(url), {flag:'wx', mode:0o600})
  renameSync(temporary, file)
  console.log('Linked local development database. Run goverun deploy from this directory.')
}

export function localSource(project, app) {
  if (process.env.GOVERUN_DEV_DATABASE_URL !== undefined) return process.env.GOVERUN_DEV_DATABASE_URL
  const file = location(project, app, false)
  if (!file || !existsSync(file)) return undefined
  const stat = lstatSync(file)
  if (!stat.isFile() || (stat.mode & 0o077) || (process.getuid && stat.uid !== process.getuid()))
    throw new Error('Unsafe development link. Run goverun inspect --link to replace it.')
  return linkCandidate(readFileSync(file, 'utf8'))
}
