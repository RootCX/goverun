#!/usr/bin/env node
import { parseArgs } from 'node:util'
import { basename, dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { existsSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from 'node:fs'
import { spawnSync } from 'node:child_process'
import { homedir, tmpdir } from 'node:os'
import { initPolicy, policy, snapshot } from './schema.mjs'
import { linkCandidate, linkSource, localSource } from './source.mjs'
import { mounts } from './mounts.mjs'
import { remote } from './remote.mjs'

const root = dirname(fileURLToPath(import.meta.url))
const read = file => JSON.parse(readFileSync(file, 'utf8'))
const { version } = read(join(root, 'package.json'))
const help = `Goverun ${version}

  goverun demo [stop|reset] [--no-open]  Explore permissions in an isolated local app
  goverun init [name]                   Create and run a local app
  goverun create [name]                 Create a project without starting Docker
  goverun inspect [directory] [--app ID] [--schema NAME] [--link]
                                        Inspect a dev database. --link saves its loopback URL and password locally.
  goverun deploy [directory]            Deploy a Dockerfile from this directory
  goverun up | stop                     Start or pause local services
  goverun login APP [USER]              Print a local sign-in link
  goverun access APP ROLE [USER]        Grant editor, viewer or none
  goverun logs APP | audit APP          Inspect a local deployment

  goverun login --server URL [--provider ID]   Sign in with your company account
  goverun deploy [directory] --server URL --app ID --image REPO@sha256:DIGEST [--adoption FILE]
  goverun import ID FILE --server URL --app APP  Import an approved batch once
  goverun review ID --server URL --app APP
  goverun approve|reject ID --plan SHA256 --server URL --app APP
  goverun status ID --server URL --app APP
  For automation, use GOVERUN_TOKEN or --token-file. Add --wait to follow a deployment.
  goverun operator --help               Manage a tenant as a platform operator`

function run(cmd, args, extra = {}) {
  const result = spawnSync(cmd, args, { stdio: 'inherit', env: { ...process.env, ...extra } })
  if (result.error) throw result.error
  if (result.status !== 0) throw new Error(cmd + ' failed with status ' + result.status)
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
    adoption: {type:'string'}, link: {type:'boolean'}, schema: {type:'string'}, plan: {type:'string'},
    provider: { type: 'string' }, app: { type: 'string' }, server: { type: 'string' }, image: { type: 'string' },
    'token-file': { type: 'string' }, 'request-id': { type: 'string' }, wait: { type: 'boolean' }
  } })
  if (command === 'login' && values.server && !positionals.length &&
      Object.keys(values).every(key => ['server','provider'].includes(key)))
    return remote(command, null, values, [])
  if (command === 'inspect' && positionals.length <= 1 && Object.keys(values).every(k => ['app','schema','link'].includes(k))) {
    const dir = resolve(positionals[0] ?? '.')
    if (!values.link) return initPolicy(dir, appId(values.app ?? basename(dir)), values.schema)
    const url = linkCandidate()
    const config = policy(dir)
    const id = appId(values.app ?? config?.appId ?? basename(dir))
    if (config) {
      if (config.appId !== id || (values.schema && values.schema !== (config.schema ?? 'public')))
        throw new Error('Link the same app and schema as governance.json.')
      snapshot(config, url)
    } else initPolicy(dir, id, values.schema)
    return linkSource(dir, id, url)
  }
  if ((values.adoption !== undefined && command !== 'deploy') || values.link || values.provider || values.schema || (values.server && !['deploy','status','review','approve','reject','import'].includes(command))) throw new Error(help)
  if (command === 'status' || Object.keys(values).some(key => key !== 'app')) {
    if (!values.server || !values.app) throw new Error('Remote deployments require --server and --app.')
    const id = appId(values.app)
    if (command === 'deploy' && positionals.length <= 1) {
      const config = policy(resolve(positionals[0] ?? '.'))
      if (config && config.appId !== id) throw new Error('The governance policy belongs to another app.')
      if (config) values.contract = snapshot(config)
      else if (positionals.length) throw new Error('Expected governance.json in the supplied directory.')
      return remote(command, id, values, [])
    }
    return remote(command, id, values, positionals)
  }
  const bundled = existsSync(join(root, 'runtime/images.json'))
  const runtime = join(root, bundled ? 'runtime' : '..')
  const local = bundled ? resolve(process.env.GOVERUN_HOME || join(homedir(), '.goverun')) : resolve(runtime, '.goverun')
  const env = {
    GOVERUN_STATE_DIR: local,
    GOVERUN_DEV_DATABASE_URL: undefined,
    GOVERUN_TOKEN: undefined,
    GOVERUN_IMPORT_FILE: undefined,
    COMPOSE_PROJECT_NAME: bundled ? process.env.GOVERUN_PROJECT || 'goverun-local' : process.env.COMPOSE_PROJECT_NAME,
    GOVERUN_SQL_IMAGE: bundled ? read(join(runtime, 'images.json')).sql : undefined,
  }
  const invoke = (...cmd) => {
    if (bundled && cmd[0] !== 'create') env.GOVERUN_MOUNTS ??= mounts(runtime, local)
    run('bash', [join(runtime, 'goverun'), ...cmd], env)
  }
  if (['init', 'create', 'deploy'].includes(command)) {
    if (positionals.length > 1) throw new Error('Provide one directory.')
    const project = resolve(positionals[0] ?? (command === 'deploy' ? '.' : 'tasks'))
    const manifest = join(project, 'manifest.json')
    const config = command === 'deploy' ? policy(project) : null
    const declared = config?.appId ?? (command === 'deploy' && existsSync(manifest) ? read(manifest).appId : null)
    const id = appId(values.app ?? declared ?? basename(project))
    if (declared != null && id !== declared) throw new Error('App ID must match the project configuration.')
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
    const schema = config && snapshot(config, localSource(project, id))
    const temp = schema && mkdtempSync(join(tmpdir(), 'goverun-deploy-'))
    try {
      if (schema) {
        env.GOVERUN_IMPORT_FILE = join(temp,'contract.json')
        writeFileSync(env.GOVERUN_IMPORT_FILE, JSON.stringify(schema), {mode:0o600})
      }
      invoke('up')
      return invoke('deploy', id)
    } finally {
      if (temp) rmSync(temp,{recursive:true,force:true})
    }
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
