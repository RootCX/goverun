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
import { batch, customerId, remote } from './remote.mjs'

const root = dirname(fileURLToPath(import.meta.url))
const read = file => JSON.parse(readFileSync(file, 'utf8'))
const { version } = read(join(root, 'package.json'))
const help = `Goverun ${version}

  goverun demo [stop|reset] [--no-open]  Explore permissions in an isolated local app
  goverun init [name]                   Create and run a local app
  goverun create [name]                 Create a project without starting Docker
  goverun inspect [directory] [--app ID] [--schema NAME] [--link]
                                        Draft or check governance.json. --link saves the loopback dev URL and password locally.
  goverun deploy [directory]            Deploy a Dockerfile from this directory
  goverun up | stop                     Start or pause local services
  goverun login APP [USER]              Print a local sign-in link
  goverun access APP ROLE [USER]        Grant viewer, editor, editor-delete or none
  goverun seed --app APP FILE           Load a synthetic local catalog or identity fixture
  goverun link-user|unlink-user --app APP USER CUSTOMER_ID
                                        Map a local test user to a private integer owner
  goverun logs APP | audit APP          Inspect a local deployment

  goverun login --server URL [--provider ID]   Sign in with your company account
  goverun login APP --server URL        Print a private sign-in link using that account
  goverun audit --server URL --app APP [--trace UUID] [--after ID]
                                        Read a page of governance events for this app
  goverun deploy [directory] --server URL --app ID --image REPO@sha256:DIGEST [--adoption FILE]
  goverun import ID FILE --server URL --app APP  Import an approved batch once
  goverun review ID --server URL --app APP
  goverun approve|reject ID --plan SHA256 --server URL --app APP
  goverun link-user|unlink-user --app APP --server URL --plan SHA256 USER_UUID CUSTOMER_ID
  goverun action NAME --app APP --server URL --record ID --request-id UUID
  goverun status ID --server URL --app APP
  For automation, use GOVERUN_TOKEN or --token-file. Add --wait to follow a deployment.
  goverun operator --help               Manage a tenant as a platform operator`

function run(cmd, args, extra = {}, input) {
  const result = spawnSync(cmd, args, { input, stdio: input ? ['pipe','inherit','inherit'] : 'inherit', env: { ...process.env, ...extra } })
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
    trace: {type:'string'}, after: {type:'string'},
    provider: { type: 'string' }, app: { type: 'string' }, server: { type: 'string' }, image: { type: 'string' },
    'token-file': { type: 'string' }, 'request-id': { type: 'string' }, record: { type: 'string' }, wait: { type: 'boolean' }
  } })
  if (command === 'action') {
    if (!values.app || !values.server || Object.keys(values).some(k => !['app','server','record','request-id','token-file'].includes(k)))
      throw new Error('Use goverun action NAME --app APP --server URL --record ID --request-id UUID.')
    return remote(command,appId(values.app),values,positionals)
  }
  if (values.record !== undefined) throw new Error('Only goverun action accepts --record.')
  if (command === 'login' && values.server) {
    if (!positionals.length && Object.keys(values).every(k => ['server','provider'].includes(k)))
      return remote(command, null, values, [])
    if (positionals.length === 1 && Object.keys(values).every(k => ['server','token-file'].includes(k)))
      return remote(command, appId(positionals[0]), values, [])
    throw new Error('Use goverun login --server URL for company sign-in or goverun login APP --server URL to open an app.')
  }
  if (command === 'audit' && Object.keys(values).length) {
    if (!values.server || !values.app || positionals.length ||
        Object.keys(values).some(k => !['server','app','trace','after','token-file'].includes(k)))
      throw new Error('Use goverun audit --server URL --app APP [--trace UUID] [--after ID].')
    return remote(command, appId(values.app), values, [])
  }
  if (values.trace !== undefined || values.after !== undefined) throw new Error('Only goverun audit accepts --trace and --after.')
  if (command === 'inspect' && positionals.length <= 1 && Object.keys(values).every(k => ['app','schema','link'].includes(k))) {
    const dir = resolve(positionals[0] ?? '.')
    const config = policy(dir)
    const id = appId(values.app ?? config?.appId ?? basename(dir))
    const url = values.link ? linkCandidate() : config && localSource(dir,id)
    if (config) {
      if (config.appId !== id || (values.schema && values.schema !== (config.schema ?? 'public')))
        throw new Error('Inspect the same app and schema as governance.json.')
      snapshot(config, url)
      console.log('Checked the existing governance.json without changing it.')
    } else initPolicy(dir, id, values.schema)
    if (values.link) linkSource(dir, id, url)
    return
  }
  const mapping = ['link-user','unlink-user'].includes(command)
  if (mapping || command === 'seed') {
    if (!values.app) throw new Error('Supply --app APP.')
    const id = appId(values.app)
    if (mapping && values.server && Object.keys(values).every(k => ['app','server','token-file','plan'].includes(k)))
      return remote(command,id,values,positionals)
    if (Object.keys(values).some(k => k !== 'app')) throw new Error(help)
    if (mapping) {
      if (positionals.length !== 2 || !/^[a-z][a-z0-9_]{0,30}$/.test(positionals[0]))
        throw new Error('Supply a local test user name and customer ID, e.g. --app shop paul 42.')
      customerId(positionals[1])
    } else if (positionals.length !== 1) throw new Error('Supply a synthetic JSON file with table and rows.')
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
    run('bash', [join(runtime, 'goverun'), ...cmd], env, command === 'seed' ? batch(positionals[0]).bytes : undefined)
  }
  if (mapping) return invoke(command,appId(values.app),...positionals)
  if (command === 'seed') return invoke(command,appId(values.app))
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
  if (!name || options.some((x,i) => !(command === 'access' && i === 0 && x === 'editor-delete') && !/^[a-z][a-z0-9_]{0,30}$/.test(x))) throw new Error(help)
  invoke(command, appId(name), ...options)
}

main(process.argv.slice(2)).catch(error => {
  console.error(error.message)
  process.exitCode = 1
})
