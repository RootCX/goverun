import { localDocker, runDocker } from './docker.mjs'
import { randomBytes } from 'node:crypto'
import { cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { localNetworks, mounts } from './mounts.mjs'

export function createApp(template, project, id) {
  try { mkdirSync(project) }
  catch (error) {
    if (error.code === 'EEXIST') throw new Error('Choose a new directory. Existing files are never replaced.')
    throw error
  }
  for (const name of readdirSync(template)) {
    cpSync(join(template,name),join(project,name),{recursive:true,force:false,errorOnExist:true})
  }
  const files = ['manifest.json']
  if (existsSync(join(template,'index.html'))) {
    files.push('index.html')
    writeFileSync(join(project,'.goverun-static'),'')
  }
  for (const name of files) {
    const file = join(project,name)
    writeFileSync(file,readFileSync(file,'utf8').replaceAll('__APP_ID__',id))
  }
  console.log('Created '+project)
}

const probe = [
  'for (let retry=0;retry<60;retry++) {',
  '  try {const socket=await Bun.connect({hostname:process.argv[1],port:8080,socket:{data(){}}});socket.end();process.exit(0)}',
  '  catch {await Bun.sleep(500)}',
  '} process.exit(1)'
].join('\n')

// JSON is valid Compose YAML. Keep app.yaml compatible with existing local profiles.
function appServices(app, image, sql, password, bundled) {
  const host = app.replaceAll('_','-')
  const network = 'net-'+host
  const restricted = {cap_drop:['ALL'],security_opt:['no-new-privileges:true']}
  const web = {
    image, pull_policy:'never', networks:[network], ...restricted, pids_limit:256, init:true,
    environment:{PORT:'8080',GOVERUN_APP:app}
  }
  const services = { core:{networks:{[network]:{}}}, ['web-'+host]:web }
  if (password) {
    const connector = 'sql-'+host
    services[connector] = {
      image:sql, pull_policy:bundled?'missing':'never', networks:[network,'database'],
      environment:{APP:app,PASSWORD:password}, ...restricted, read_only:true, tmpfs:['/tmp'],
      depends_on:{postgres:{condition:'service_healthy'}}
    }
    web.depends_on = [connector]
    web.environment.DATABASE_URL = 'postgresql://app@'+connector+':6432/goverun?sslmode=disable'
    // Recreate the app's connection pool when the connector password rotates.
    web.labels = {'io.goverun.deployment':randomBytes(16).toString('hex')}
  }
  return {services,networks:{[network]:{internal:true}}}
}

export function composeRuntime(runtime, settings, {bundled,trial,fixtures}) {
  const {GOVERUN_STATE_DIR:home, COMPOSE_PROJECT_NAME:name} = settings
  const dir = join(home,'.goverun')
  const port = settings.GOVERUN_CORE_PORT ?? process.env.GOVERUN_CORE_PORT ?? '9100'
  const web = settings.GOVERUN_WEB_PORT ?? process.env.GOVERUN_WEB_PORT ?? '9101'
  if (![port,web].every(p=>/^[1-9]\d{0,4}$/.test(p) && Number(p)<=65535)) throw new Error('Invalid local port.')
  if (port===web) throw new Error('Use different Core and web ports.')
  if (!/^[a-z0-9][a-z0-9_-]*$/.test(name)) throw new Error('Invalid local project name.')
  const env = {
    ...localDocker(), COMPOSE_PROJECT_NAME:name, COMPOSE_DISABLE_ENV_FILE:'1',
    GOVERUN_CORE_PORT:port, GOVERUN_WEB_PORT:web
  }
  if (settings.DOCKER_HOST) env.DOCKER_HOST = settings.DOCKER_HOST
  if (bundled || trial) {
    settings.GOVERUN_MOUNTS ??= mounts(runtime,home)
    env.GOVERUN_MOUNTS = settings.GOVERUN_MOUNTS
  }
  const trialFile = join(dir,'trial.yaml')
  const accounts = join(dir,'accounts.json')
  const networks = join(dir,'networks.json')
  const save = (path,value) => writeFileSync(path,JSON.stringify(value),{mode:0o600})
  const say = message => { if (!trial) console.log(message) }

  function docker(args,{input,log,extra,quiet}={}) {
    const result = runDocker(args,{
      cwd:home,env:{...env,...extra},input,encoding:'utf8',maxBuffer:8*1024*1024,
      timeout:trial?600000:undefined,stdio:['pipe',trial||log?'pipe':quiet?'ignore':'inherit',trial||log?'pipe':'inherit']
    })
    if (log) writeFileSync(log,(result.stdout||'')+(result.stderr||''),{mode:0o600})
    if (result.status!==0) {
      if (result.error?.code==='ENOENT') throw new Error('Install Docker with Compose and start Docker.')
      throw new Error('Docker '+args[0]+' failed.'+(log?' See '+log+'.':''))
    }
    return result.stdout
  }

  function compose(args,options) {
    const files = [join(runtime,'compose.yaml')]
    for (const entry of existsSync(dir) ? readdirSync(dir,{withFileTypes:true}) : []) {
      if (entry.isDirectory() && /^[a-z][a-z0-9_]{0,30}$/.test(entry.name))
        files.push(join(dir,entry.name,'app.yaml'))
    }
    files.push(accounts)
    if (trial && !bundled) files.push(trialFile)
    if (bundled || trial) files.push(networks)
    return docker(['compose',...files.filter(existsSync).flatMap(file=>['-f',file]),...args],options)
  }

  function up() {
    mkdirSync(dir,{recursive:true,mode:0o700})
    if (bundled || trial) localNetworks(home,undefined,settings.GOVERUN_SUBNET_PREFIX)
    if (trial && !bundled) {
      const image = name+'-core:local'
      save(trialFile,{services:{core:{image},operator:{image}}})
    }
    say('Starting Goverun…')
    // Restore Core first so a corrected image can replace a broken deployment.
    const services = bundled && settings.GOVERUN_PROJECT_DIR ? ['core'] : []
    compose(['up','--wait',bundled?'--no-build':'--build','--quiet-pull',...services],{log:join(dir,'start.log')})
    say('Goverun is ready at http://127.0.0.1:'+port+'/ready')
  }

  function operator(args,body=Buffer.alloc(0),secret,webApp=true) {
    const extra = {GOVERUN_WEB:webApp?'1':'0',CONNECTOR_SECRET:secret}
    const flags = ['-e','GOVERUN_WEB','-e','CONNECTOR_SECRET']
    if (existsSync(accounts)) {
      const file = settings.GOVERUN_SESSION_FILE
      const token = file && readFileSync(file)
      if (!token?.length) throw new Error('Run goverun login.')
      body = Buffer.concat([token,Buffer.from('\n'),body])
      flags.push('-e','GOVERUN_SIGNED=1')
    } else if (!trial && !fixtures) throw new Error('Run goverun up to create your organization first.')
    return compose(['run','--rm','--no-deps','-T',...flags,'operator',...args],{input:body,extra})
  }

  function deploy(app,contract) {
    const project = settings.GOVERUN_PROJECT_DIR
    if (bundled || trial) localNetworks(home,app,settings.GOVERUN_SUBNET_PREFIX)
    if (existsSync(join(project,'.goverun-static'))) {
      const output = mkdtempSync(join(tmpdir(),'goverun-static-'))
      try {
        docker(['build','--progress=quiet','--output','type=local,dest='+output,project])
        return operator(['deploy',app],readFileSync(join(output,'release.tar')),undefined,false)
      } finally { rmSync(output,{recursive:true,force:true}) }
    }
    const state = join(dir,app)
    const manifest = join(project,'manifest.json')
    const passwordFile = join(state,'password')
    const sql = contract || existsSync(manifest)
    if (!sql && existsSync(passwordFile))
      throw new Error('This app has a data contract. Restore governance.json or manifest.json before redeploying.')
    const image = name+'-app-'+app+':local'
    say('Building '+app+'…')
    docker(['build','-q','-t',image,project],{quiet:true})
    mkdirSync(state,{recursive:true,mode:0o700})
    let password,connector
    if (sql) {
      connector = settings.GOVERUN_SQL_IMAGE
      if (!bundled) {
        connector = (trial?name:'goverun')+'-sql:local'
        docker(['build','-q','-f',join(runtime,'docker/Sql.Dockerfile'),'-t',connector,join(runtime,'docker')],{quiet:true})
      }
      if (!connector) throw new Error('Missing local SQL connector image.')
      operator(['close',app])
      password = randomBytes(32).toString('hex')
      writeFileSync(passwordFile,password+'\n',{mode:0o600})
    }
    const config = appServices(app,image,connector,password,bundled)
    save(join(state,'app.yaml'),config)
    compose(['up','-d','--wait',...Object.keys(config.services)],{log:join(state,'start.log')})
    try { compose(['exec','-T','core','/opt/rootcx/resources/bun','-e',probe,'web-'+app.replaceAll('_','-')]) }
    catch { throw new Error('Expected '+app+' to listen on 0.0.0.0:8080. See goverun logs '+app+'.') }
    const body = contract ? Buffer.from(JSON.stringify(contract)) : sql ? readFileSync(manifest) : undefined
    return operator([contract?'import':'deploy',app],body,password)
  }

  return {up,stop:()=>compose(['stop']),deploy,operator}
}
