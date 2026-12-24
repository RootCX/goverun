#!/usr/bin/env node
import { parseArgs } from 'node:util'
import { basename, dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { existsSync, readFileSync, realpathSync } from 'node:fs'
import { spawnSync } from 'node:child_process'
import { verifyWindowsAccess, windows, within } from './platform.mjs'
import { homedir } from 'node:os'
import { appId, directoryId } from './local.mjs'
import { initPolicy, policy, snapshot } from './schema.mjs'
import { linkCandidate, linkSource, localSource } from './source.mjs'
import { checkStartup } from './check.mjs'
import { accountCommand, accountFile, initialize, localAdministrator, localOrigin, prepareAccounts, localMapping } from './accounts.mjs'
import { inspectApps, consoleHelp } from './console.mjs'
import { checkInstallation, down } from './down.mjs'
import { withTrial } from './trial.mjs'
import { composeSource } from './compose-source.mjs'
import { loadSamples, validateSamples } from './samples.mjs'
import { composeRuntime, createApp } from './compose.mjs'
import { commitArtifact, linkProject, projectLink } from './project.mjs'
import { accessToken, batch, coreOrigin, customerId, remote } from './remote.mjs'
import { interactive } from './prompts.mjs'
import { guide, welcome, nextSteps, firstDeploy, resumeDeploy } from './guide.mjs'
import { launcher } from './display.mjs'

const root = dirname(fileURLToPath(import.meta.url))
const read = file => JSON.parse(readFileSync(file, 'utf8'))
const { version } = read(join(root, 'package.json'))
const help = `Goverun ${version}

Apps and governance
  goverun ps [-a]                       List apps, status and URLs
  goverun describe [APP]                Show services, data scopes and row security
  goverun access [APP] [--user USER]    See who can use an app and what they can do
  goverun audit [APP]                   See recent activity. Filter by --changes, --denied or --user
  goverun logs [APP] [-f]               Read or follow application logs

  Omit [APP] inside the app directory. Use --json with ps, describe, access or audit.
  Use --server URL or set GOVERUN_SERVER to inspect a company server.
  Run goverun audit --help for examples and filters.

Build and deploy
  goverun                               Start the interactive guide
  goverun guide                         Choose a local setup path
  goverun example expenses              Copy and deploy the Expenses app locally
  goverun init [name]                   Create and deploy a Next.js task list
  goverun create [name]                 Create the same task list without deploying it
  goverun inspect [directory] [--app ID] [--schema NAME] [--compose SERVICE]
                                        Draft or check governance.json. Use --catalog to see metadata without writing.
                                        --link remembers a local Compose service or loopback URL including its password.
  goverun check [directory]             Check policy and isolated container startup without deployment
  goverun check --trial [--app ID] [--probe PATH]  Test a fresh local deployment, sign-in, HTTP and committed ORM bindings
  goverun deploy [directory]            Choose a destination or deploy to the linked app
  goverun deploy --local                Use the local installation for this deployment
  goverun stop                          Pause local services
  goverun down                          Remove local containers and networks. Keep data.
  goverun down -v                       Reset the local installation after confirmation
  goverun down --volumes --yes          Reset without prompting (also -v -y)

Accounts and permissions
  goverun up [--totp | --no-browser]    Start Goverun and create an administrator passkey
  goverun setup --server URL [--totp]   Initialize a native tenant with its installation key
  goverun users                         List accounts and pending invitations
  goverun users audit                   Inspect the last 100 account events
  goverun users invite|cancel EMAIL      Issue or cancel a private activation code
  goverun users disable|enable EMAIL     Suspend or restore an account
  goverun activate [--totp]             Accept an invitation and set up MFA
  goverun login [--totp | --no-browser] Sign in with a passkey or company SSO
  goverun passkey add [--totp]          Add a backup passkey or upgrade a TOTP account
  goverun auth policy [POLICY]          Show or set passkey-preferred or passkey-only
  goverun login APP                     Get a private link to the app as the signed-in user
  goverun whoami                        Show your signed-in account
  goverun logout                        Sign out of the CLI or revoke all native sessions
  goverun recover [--lost-authenticator] Reset credentials with your recovery code and remaining factor
  goverun access APP ROLE EMAIL          Set viewer, editor, editor-delete or none
  goverun roles                         List roles and permissions
  goverun roles create ROLE PERM...     Create a custom role
  goverun roles assign|revoke ROLE EMAIL
  goverun connections [--json]          List your personal MCP authorizations
  goverun connections revoke ID         Disconnect one of your own authorizations
  goverun connections --admin [--user UUID | --client ID | --policy KEY] [--after UUID]
  goverun connections revoke --admin (ID | --user UUID | --client ID | --policy KEY | --all) [--confirm SHA256]
  goverun connections trace TRACE       Inspect a request with audit access
  goverun approvals review < proposal.json
  goverun approvals approve|reject --confirm SHA256 < proposal.json
  goverun link-user|unlink-user --app APP EMAIL CUSTOMER_ID
  Use --server URL or GOVERUN_SERVER for a remote account.

Company server
  goverun source-hash [directory]      Hash a trusted checkout for independent source approval
  goverun link --server URL [--app ID] [--repository REGISTRY/REPO]
  goverun link                          Show this directory's deployment target
  goverun unlink                        Remove only this directory's deployment link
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

async function main([command, ...args], {fromWelcome, confirmed}={}) {
  if (!command && interactive()) return welcome({run:main,root,version})
  if (command === 'help' && args.length === 1) return main([args[0],'--help'])
  if (!command) return console.log(`Goverun ${version}

  goverun up         Start Goverun and set up your organization
  goverun guide      Explore permissions or connect your own app
  goverun down       Remove local containers. Add -v to reset all local data.
  goverun login      Sign in to your account
  goverun users      Manage employees and invitations
  goverun deploy     Deploy this app
  goverun ps         List running apps
  goverun describe   See how this app is governed
  goverun access     See who can use it
  goverun audit      Review recent activity
  goverun logs -f    Follow the app logs

Run goverun --help for all commands.`)
  if (['-h','--help','help'].includes(command)) return console.log(help)
  if (['--version', '-v'].includes(command)) return console.log(version)
  if (command === 'ls') command = 'ps'
  const reading = ['ps','describe','access','audit','logs'].includes(command)
  if (command !== 'operator' && args.some(a => a === '-h' || a === '--help')) {
    if (reading) return console.log(consoleHelp(command))
    const usage = help.split('\n').filter(line => line.startsWith('  goverun '+command+' '))
    return console.log(usage.length && !['check','inspect'].includes(command) ? usage.join('\n') : help)
  }
  if (command === 'source-hash') {
    if (args.length > 1) throw new Error('Use goverun source-hash [directory].')
    const {source} = commitArtifact(resolve(args[0] ?? '.'))
    const {createHash} = await import('node:crypto')
    return console.log(createHash('sha256').update(source).digest('hex'))
  }
  const profile = resolve(process.env.GOVERUN_HOME || join(homedir(), '.goverun'))
  verifyWindowsAccess(profile)
  if (command === 'link' || command === 'unlink') return linkProject(command, args)
  const bundled = existsSync(join(root, 'runtime/images.json'))
  const projectName = bundled ? process.env.GOVERUN_PROJECT || 'goverun-local' : process.env.COMPOSE_PROJECT_NAME || 'goverun'
  const runtime = join(root, bundled ? 'runtime' : '..')
  const local = bundled ? profile : resolve(runtime, '.goverun')
  if (windows && !bundled) verifyWindowsAccess(local)
  const state = bundled ? local : runtime
  const fixtures = process.env.GOVERUN_TEST_FIXTURES === '1' && /^gvrtest[a-z0-9_-]*$/.test(projectName)
    && !existsSync(accountFile(state))
  const explicit = args.some(a => a === '--server' || a.startsWith('--server='))
  const company = explicit || process.env.GOVERUN_SERVER !== undefined
  const onboarding = {root, bundled, state, run:main}
  if (command === 'guide' || command === 'example') {
    if (company || process.env.GOVERUN_TOKEN) throw new Error('Use a local administrator session for the guide.')
    if (command === 'guide' ? args.length !== 0 : args.length !== 1 || args[0] !== 'expenses')
      throw new Error('Use '+launcher+' guide or '+launcher+' example expenses.')
    return guide(onboarding, command === 'example')
  }
  if (command === 'down') {
    if (company) throw new Error('goverun down only works locally. Remove --server or unset GOVERUN_SERVER.')
    return down(args, runtime, state, projectName)
  }
  const auditServer = command === 'audit' && company && args.some(a => a === '--app' || a.startsWith('--app='))
  const raw = command === 'audit' && args.length === 2 && args[1] === '--raw' && !args[0].startsWith('-')
  const accessArgs = command==='access' ? parseArgs({args,allowPositionals:true,strict:false,options:{
    server:{type:'string'},'token-file':{type:'string'},user:{type:'string'},json:{type:'boolean'}
  }}).positionals : []
  const change = accessArgs.length>=2
  if (['whoami','logout','setup','users','activate','recover','roles','passkey','auth','connections','approvals'].includes(command) ||
      ((!fixtures || company) && (command==='login' || change)))
    return accountCommand(command,args,appId,state)
  if (raw && (!fixtures || company)) throw new Error('Use goverun audit APP --json.')
  if (reading && !auditServer && !raw && !change) {
    if (!company && !fixtures) {
      if (command === 'logs') await localAdministrator()
      else return inspectApps(command,args,projectName,appId,localOrigin())
    }
    return inspectApps(command,args,projectName,appId)
  }
  if (company && !explicit && ['init','up','stop','link-user','unlink-user','seed'].includes(command))
    throw new Error('A company server is selected. Pass --server explicitly for company changes or unset GOVERUN_SERVER for local use.')
  if (change && (!['viewer','editor','editor-delete','none'].includes(args[1]) || args.length > 3))
    throw new Error('Use goverun access APP --user USER to inspect grants or goverun access APP viewer|editor|editor-delete|none [USER] to change them.')
  if (raw) args.pop()
  if (command === 'operator') {
    const script = ['bootstrap', 'recover'].includes(args[0]) ? args.shift().replace(/^recover$/, 'recovery') : 'onprem'
    return run('python3', ['-B', join(root, 'operator', script + '.py'), ...args])
  }
  let setupOptions={}
  if (command==='up') {
    const flag={type:'boolean'}
    const setup=parseArgs({args,options:{stdin:flag,totp:flag,'no-browser':flag}})
    setupOptions=setup.values
    if (Object.keys(setupOptions).length>1) throw new Error('Choose --totp, --no-browser or --stdin.')
    args=[]
  }
  const { values, positionals } = parseArgs({ args, allowPositionals: true, options: {
    ...(auditServer ? {json:{type:'boolean'}} : {}),
    local: {type:'boolean'}, trial: {type:'boolean'}, probe: {type:'string'}, compose: {type:'string'}, catalog: {type:'boolean'}, sample: {type:'string'},
    adoption: {type:'string'}, link: {type:'boolean'}, schema: {type:'string'}, plan: {type:'string'},
    trace: {type:'string'}, after: {type:'string'},
    provider: { type: 'string' }, app: { type: 'string' }, server: { type: 'string' }, image: { type: 'string' },
    'token-file': { type: 'string' }, 'request-id': { type: 'string' }, record: { type: 'string' }, wait: { type: 'boolean' }
  } })
  if (values.local) {
    if (command !== 'deploy' || company || Object.keys(values).some(key => !['app','local'].includes(key)))
      throw new Error('Use goverun deploy --local without a server or remote options.')
    delete values.local
  } else if (command === 'deploy' && !explicit && positionals.length <= 1) {
    const dir = resolve(positionals[0] ?? '.')
    const target = projectLink(dir)
    if (confirmed && (target?.server!==confirmed.server || target.app!==confirmed.app || target.repository!==confirmed.repository))
      throw new Error('The deployment target changed. Check '+launcher+' link and confirm the new destination.')
    if (target) {
      if (Object.keys(values).some(k => !['app','request-id','wait'].includes(k)) ||
          (values.app !== undefined && appId(values.app) !== target.app))
        throw new Error('Use goverun deploy for this link or specify --server, --app and --image together.')
      if (process.env.GOVERUN_TOKEN && !process.env.GOVERUN_SERVER)
        throw new Error('Set GOVERUN_SERVER for this token or sign in with goverun login.')
      const config = policy(dir)
      if (config && config.appId !== target.app) throw new Error('The governance policy belongs to another app.')
      console.error('Deploying '+target.app+' to '+target.server)
      if (!confirmed && !args.length && interactive() && !process.env.GOVERUN_TOKEN &&
          !await resumeDeploy(main,target)) return
      accessToken(coreOrigin(target.server))
      const artifact = commitArtifact(dir, target.repository)
      const contract = config && snapshot(config, localSource(dir,target.app).source)
      if (contract) console.error('A second reviewer must approve this database plan before rollout.')
      return remote(command, target.app, {...values,server:target.server,...artifact,contract:contract ?? undefined,wait:true}, [])
    }
    if (!args.length && interactive() && !fixtures && !process.env.GOVERUN_TOKEN)
      return firstDeploy(main)
    if (company) throw new Error('Link this directory with goverun link or pass --server, --app and --image explicitly.')
  }
  if (company && (command === 'login' || auditServer)) values.server ??= process.env.GOVERUN_SERVER
  if (company && values.server !== undefined && !values.server.trim()) throw new Error('Specify your Goverun server URL.')
  const { trial, probe = '/' } = values
  if (trial || values.probe !== undefined) {
    if (command !== 'check' || !trial || positionals.length || Object.keys(values).some(k => !['trial','probe','app'].includes(k)))
      throw new Error('Run goverun check --trial [--app ID] [--probe PATH] from the app directory.')
    if (!/^\/(?!\/)[A-Za-z0-9._~/-]*$/.test(probe) || probe.split('/').some(s => s === '.' || s === '..' || s === '.goverun'))
      throw new Error('Use an application GET path such as / or /books.')
    delete values.trial
    delete values.probe
  }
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
      return remote(command, appId(positionals[0],true), values, [])
    throw new Error('Use goverun login --server URL for company sign-in or goverun login APP --server URL to open an app.')
  }
  if (command === 'audit' && Object.keys(values).length) {
    if (!values.server || !values.app || positionals.length ||
        Object.keys(values).some(k => !['server','app','trace','after','token-file','json'].includes(k)))
      throw new Error('Use goverun audit --server URL --app APP [--trace UUID] [--after ID].')
    return remote(command, appId(values.app,true), values, [])
  }
  if (values.trace !== undefined || values.after !== undefined) throw new Error('Only goverun audit accepts --trace and --after.')
  if (command === 'inspect') {
    if (positionals.length > 1 || Object.keys(values).some(k => !['app','schema','link','compose','catalog','sample'].includes(k)))
      throw new Error('Use goverun --help for local inspection options.')
    const dir = resolve(positionals[0] ?? '.')
    const config = policy(dir)
    const id = appId(values.app ?? config?.appId ?? directoryId(dir))
    if (config && (config.appId !== id || (values.schema && values.schema !== (config.schema ?? 'public'))))
      throw new Error('Inspect the same app and schema as governance.json.')
    if (values.catalog && values.link) throw new Error('--catalog only reads metadata. Link after checking the policy.')
    if (values.sample !== undefined && (!values.link || !config || !values.sample))
      throw new Error('Use --sample FILE with --link after preparing governance.json.')
    const source = values.compose !== undefined ? composeSource(dir, values.compose)
      : values.link ? linkCandidate() : localSource(dir,id).source
    let samples
    if (config && !values.catalog) {
      const checked = snapshot(config, source)
      if (values.sample) samples = loadSamples(dir, values.sample, checked)
      console.log('Checked the existing governance.json without changing it.')
    } else initPolicy(dir, id, values.schema ?? config?.schema, source, values.catalog)
    if (values.link) linkSource(dir, id, source, samples)
    return
  }
  if (['compose','catalog','sample'].some(k => k in values)) throw new Error('These options require goverun inspect.')
  if (command === 'seed' && !fixtures) throw new Error('Use a reviewed import for existing rows.')
  const mapping = ['link-user','unlink-user'].includes(command)
  if (mapping || command === 'seed') {
    if (!values.app) throw new Error('Supply --app APP.')
    const id = appId(values.app)
    if (mapping && values.server && Object.keys(values).every(k => ['app','server','token-file','plan'].includes(k)))
      return remote(command,id,values,positionals)
    if (Object.keys(values).some(k => k !== 'app')) throw new Error(help)
    if (mapping && !fixtures) return localMapping(command,id,positionals)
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
  const env = {
    GOVERUN_STATE_DIR: state,
    COMPOSE_PROJECT_NAME: projectName,
    GOVERUN_SQL_IMAGE: bundled ? read(join(runtime, 'images.json')).sql : undefined,
  }
  function useLocalInstallation() {
    env.DOCKER_HOST = checkInstallation(runtime,state,projectName).host
  }
  const compose = (settings=env) => composeRuntime(runtime,settings,{bundled,trial,fixtures})
  if (mapping) return compose().operator([command,appId(values.app),...positionals])
  if (command === 'seed') return compose().operator([command,appId(values.app)],batch(positionals[0]).bytes)
  if (['init', 'create', 'deploy', 'check'].includes(command)) {
    if (positionals.length > 1) throw new Error('Provide one directory.')
    const existing = command === 'deploy' || command === 'check'
    const project = resolve(positionals[0] ?? (existing ? '.' : 'tasks'))
    const manifest = join(project, 'manifest.json')
    const config = existing ? policy(project) : null
    const declared = config?.appId ?? (existing && existsSync(manifest) ? read(manifest).appId : null)
    const id = appId(values.app ?? declared ?? (existing ? directoryId(project) : basename(project)))
    if (declared != null && id !== declared) throw new Error('App ID must match the project configuration.')
    env.GOVERUN_PROJECT_DIR = project
    if (!existing) {
      if (existsSync(project)) throw new Error('Directory already exists. Choose a new name for the Next.js task list or run '+launcher+' deploy from your existing app.')
      console.log('Creating a Next.js task list with PostgreSQL…')
      createApp(bundled ? join(root,'templates/next') : join(runtime,'next'), project, id)
      if (command === 'create') return
    }
    if (!existsSync(join(project, 'Dockerfile'))) throw new Error('Add a Dockerfile listening on 0.0.0.0:8080.')
    env.GOVERUN_PROJECT_DIR = realpathSync(project)
    if (within(env.GOVERUN_PROJECT_DIR,local) || within(env.GOVERUN_PROJECT_DIR,existsSync(local) ? realpathSync(local) : local))
      throw new Error('Keep Goverun state outside the build context.')
    if (trial && process.env.GOVERUN_DEV_DATABASE_URL !== undefined)
      throw new Error('Run the trial without GOVERUN_DEV_DATABASE_URL. It needs the saved development link.')
    const {source, samples} = config ? localSource(project, id) : {}
    if (config && source === undefined)
      throw new Error('No saved development link for this app in the current profile. Ask the Goverun skill to reconnect this app, or run goverun inspect --compose SERVICE --link for local PostgreSQL.')
    const schema = config && snapshot(config,source,command !== 'deploy')
    if (schema && command === 'deploy') {
      const n = Object.keys(schema.tables).length
      console.log('Policy checked · '+n+(n === 1 ? ' table' : ' tables'))
    }
    if (samples && (trial || fixtures)) {
      validateSamples(samples, schema)
      schema.localSamples = samples
      if (command !== 'deploy') console.log('Temporary trial data · ' + Object.keys(samples).join(', '))
    }
    if (command === 'check' && !trial) {
      const core = bundled ? read(join(runtime,'images.json')).core : 'goverun-core:local'
      return checkStartup(project, id, !!schema || existsSync(manifest), core)
    }
    const deploy = settings => {
      const local = compose(settings)
      local.up()
      return local.deploy(id,schema)
    }
    if (trial) return withTrial(runtime,env,id,probe,schema,deploy)
    if (!fixtures) {
      if (!existsSync(accountFile(state))) throw new Error('Run goverun up to create your organization first.')
      useLocalInstallation()
      env.GOVERUN_SESSION_FILE = await localAdministrator()
    }
    deploy(env)
    if (!fixtures) nextSteps(id)
    return
  }
  if (values.app || !['up','stop','login','access','audit'].includes(command)) throw new Error(help)
  if (['up', 'stop'].includes(command)) {
    if (positionals.length) throw new Error(help)
    if (!fixtures) useLocalInstallation()
    if (command==='up' && !fixtures) {
      prepareAccounts(state,projectName)
      compose().up()
      const first = await initialize(state,setupOptions)
      if (!setupOptions.stdin && interactive() && !process.env.GOVERUN_TOKEN) {
        if (first || fromWelcome) return guide({...onboarding, setupOptions})
        console.log('Open the setup guide with '+launcher+' guide.')
      }
      return
    }
    return compose()[command]()
  }
  const [name, ...options] = positionals
  if (!name || options.some((x,i) => !(command === 'access' && i === 0 && x === 'editor-delete') && !/^[a-z][a-z0-9_]{0,30}$/.test(x))) throw new Error(help)
  compose().operator([command,appId(name),...options])
}

main(process.argv.slice(2)).catch(error => {
  console.error(error.message)
  process.exitCode = 1
})
