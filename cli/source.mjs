import { windows, within } from './platform.mjs'
import { createHash, randomUUID } from 'node:crypto'
import { existsSync, lstatSync, mkdirSync, readFileSync, realpathSync, renameSync, writeFileSync } from 'node:fs'
import { composeSource } from './compose-source.mjs'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'

// Development credentials are machine-local and never part of a build context.
function location(project, app, create) {
  const root = realpathSync(project)
  const dir = resolve(process.env.GOVERUN_HOME || join(homedir(), '.goverun'), 'sources')
  if (within(root,dir)) throw new Error('Keep GOVERUN_HOME outside the application directory.')
  if (create) mkdirSync(dir, {recursive:true, mode:0o700})
  if (!existsSync(dir)) return null
  const path = realpathSync(dir)
  if (within(root,path)) throw new Error('Keep GOVERUN_HOME outside the application directory.')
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

export function linkSource(project, app, source, samples) {
  const file = location(project, app, true)
  const temporary = file + '.' + randomUUID()
  const connection = source.service ? {service:source.service, project:source.project} : {url:linkCandidate(source)}
  writeFileSync(temporary, JSON.stringify({...connection, samples}), {flag:'wx', mode:0o600})
  renameSync(temporary, file)
  console.log('Linked local development database. Local deploys will inspect its schema again.')
}

export function localSource(project, app) {
  if (process.env.GOVERUN_DEV_DATABASE_URL !== undefined) return {source:process.env.GOVERUN_DEV_DATABASE_URL}
  const file = location(project, app, false)
  if (!file || !existsSync(file)) return {}
  const stat = lstatSync(file)
  if (!stat.isFile() || ((!windows && stat.mode & 0o077)) || (process.getuid && stat.uid !== process.getuid()))
    throw new Error('Unsafe development link. Run goverun inspect --link to replace it.')
  const raw = readFileSync(file, 'utf8')
  if (!raw.startsWith('{')) return {source:linkCandidate(raw)} // Existing loopback links
  const {service, project:expected, url, samples} = JSON.parse(raw)
  if (service) {
    if (!expected) throw new Error('Missing Compose project. Link the development service again.')
    return {source:composeSource(project, service, expected), samples}
  }
  return {source:linkCandidate(url), samples}
}
