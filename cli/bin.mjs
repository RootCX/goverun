#!/usr/bin/env node
import { parseArgs } from 'node:util'
import { basename, dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { existsSync, readFileSync, realpathSync } from 'node:fs'
import { spawnSync } from 'node:child_process'
import { homedir } from 'node:os'
import { remote } from './remote.mjs'

const root = dirname(fileURLToPath(import.meta.url))
const read = file => JSON.parse(readFileSync(file, 'utf8'))
const { version } = read(join(root, 'package.json'))
const help = `Goverun ${version}

  goverun demo [stop|reset] [--no-open]  Explore permissions in an isolated local app
  goverun init [name]                   Create and run a local app
  goverun create [name]                 Create a project without starting Docker
  goverun deploy [directory]            Deploy a Dockerfile from this directory
  goverun up | stop                     Start or pause local services
  goverun login APP [USER]              Print a local sign-in link
  goverun access APP ROLE [USER]        Grant editor, viewer or none
  goverun logs APP | audit APP          Inspect a local deployment

  goverun login --server URL [--provider ID]   Sign in with your company account
  goverun deploy --server URL --app ID --image REPO@sha256:DIGEST
  goverun status ID --server URL --app APP
  For automation, use GOVERUN_TOKEN or --token-file. Add --wait to follow a deployment.
  goverun operator --help               Manage a tenant as a platform operator`

function run(cmd, args, extra = {}) {
  const result = spawnSync(cmd, args, { stdio: 'inherit', env: { ...process.env, ...extra } })
  if (result.error) throw result.error
  if (result.status !== 0) process.exit(result.status ?? 1)
}

function appId(name) {
  const id = name.replaceAll('-', '_')
  if (!/^[a-z][a-z0-9_]{0,30}$/.test(id) || /^(core|postgres|rootcx|pooled|public|information_schema|rootcx_system|rootcx_ext|pgmq|cron|control|operator)$|^pg_/.test(id))
    throw new Error('Use a lowercase app name starting with a letter, or pass --app <name>.')
  return id
}

async function main([command, ...args]) {
  if (!command || ['-h', '--help', 'help'].includes(command)) return console.log(help)
  if (['--version', '-v'].includes(command)) return console.log(version)
  if (command === 'demo') return (await import('./demo.mjs')).demo(args)
  if (command === 'operator') {
    const script = ['bootstrap', 'recover'].includes(args[0]) ? args.shift().replace(/^recover$/, 'recovery') : 'onprem'
    return run('python3', ['-B', join(root, 'operator', script + '.py'), ...args])
  }
  const { values, positionals } = parseArgs({ args, allowPositionals: true, options: {
    provider: { type: 'string' }, app: { type: 'string' }, server: { type: 'string' }, image: { type: 'string' },
    'token-file': { type: 'string' }, 'request-id': { type: 'string' }, wait: { type: 'boolean' }
  } })
  if (command === 'login' && values.server && !positionals.length &&
      Object.keys(values).every(key => ['server','provider'].includes(key)))
    return remote(command, null, values, [])
  if (values.provider || (values.server && !['deploy','status'].includes(command))) throw new Error(help)
  if (command === 'status' || Object.keys(values).some(key => key !== 'app')) {
    if (!values.server || !values.app) throw new Error('Remote deployments require --server and --app.')
    return remote(command, appId(values.app), values, positionals)
  }
  const local = resolve(process.env.GOVERUN_HOME || join(homedir(), '.goverun'))
  const env = {
    GOVERUN_STATE_DIR: local,
    COMPOSE_PROJECT_NAME: process.env.GOVERUN_PROJECT || 'goverun-local',
    GOVERUN_SQL_IMAGE: read(join(root, 'runtime/images.json')).sql,
  }
  const invoke = (...cmd) => run('bash', [join(root, 'runtime/goverun'), ...cmd], env)
  if (['init', 'create', 'deploy'].includes(command)) {
    if (positionals.length > 1) throw new Error('Provide one directory.')
    const project = resolve(positionals[0] ?? (command === 'deploy' ? '.' : 'tasks'))
    const manifest = join(project, 'manifest.json')
    const declared = command === 'deploy' && existsSync(manifest) ? read(manifest).appId : null
    const id = appId(values.app ?? declared ?? basename(project))
    if (declared != null && id !== declared) throw new Error('App ID must match manifest.json.')
    env.GOVERUN_PROJECT_DIR = project
    if (command !== 'deploy') {
      if (existsSync(project)) throw new Error('Choose a new directory. Use goverun deploy for an existing app.')
      invoke('create', id)
      if (command === 'create') return
    }
    if (!existsSync(join(project, 'Dockerfile'))) throw new Error('Add a Dockerfile listening on 0.0.0.0:8080.')
    env.GOVERUN_PROJECT_DIR = realpathSync(project)
    if (local === env.GOVERUN_PROJECT_DIR || local.startsWith(env.GOVERUN_PROJECT_DIR + '/'))
      throw new Error('Keep Goverun state outside the build context.')
    invoke('up')
    return invoke('deploy', id)
  }
  if (values.app || !['up','stop','login','access','audit','logs'].includes(command)) throw new Error(help)
  if (['up', 'stop'].includes(command)) {
    if (positionals.length) throw new Error(help)
    return invoke(command)
  }
  const [name, ...options] = positionals
  if (!name || options.some(x => !/^[a-z][a-z0-9_]{0,30}$/.test(x))) throw new Error(help)
  invoke(command, appId(name), ...options)
}

main(process.argv.slice(2)).catch(error => {
  console.error(error.message)
  process.exitCode = 1
})
