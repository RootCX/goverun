import { spawnSync } from 'node:child_process'
import { randomBytes, randomInt } from 'node:crypto'
import { existsSync, mkdtempSync, realpathSync, rmSync } from 'node:fs'
import { request } from 'node:http'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { localDocker, localProject } from './local.mjs'

const loopback = '127.0.0.1'

// Reserve both ports at once. Compose takes over when the trial starts.
async function ports(env, project) {
  const core = process.env.GOVERUN_CORE_PORT || '9100'
  const web = process.env.GOVERUN_WEB_PORT || '9101'
  if (core === web || ![core,web].every(p => /^[1-9]\d{0,4}$/.test(p) && Number(p) <= 65535))
    throw new Error('Use two different valid local ports.')
  const servers = []
  async function bind(port) {
    const server = createServer(socket => socket.destroy())
    await new Promise((resolve,reject) => server.once('error',reject).listen(port,loopback,resolve))
    servers.push(server)
    return String(server.address().port)
  }
  try {
    for (const [port, target] of [[core,9100],[web,9101]]) {
      try { await bind(Number(port)) } catch (error) {
        if (error.code !== 'EADDRINUSE') throw error
        // Docker can collapse consecutive port bindings into a single range in ps.
        const options = {env,encoding:'utf8',timeout:10000}
        const current = spawnSync('docker',['ps','-q','--no-trunc','--filter','label=com.docker.compose.project='+project,
          '--filter','label=com.docker.compose.service=core'],options)
        const id = current.stdout?.trim()
        const binding = current.status === 0 && /^[a-f0-9]{64}$/.test(id)
          && spawnSync('docker',['port',id,target+'/tcp'],options)
        if (binding.status !== 0 || binding.stdout.trim() !== loopback+':'+port)
          throw new Error('Local port '+port+' is already in use outside this Goverun project.')
      }
    }
    return { GOVERUN_CORE_PORT:await bind(0), GOVERUN_WEB_PORT:await bind(0) }
  } finally {
    for (const server of servers) server.close()
  }
}

export async function verifyTrial(port, app, path, output, schema, query) {
  const host = app.replaceAll('_','-')+'.localhost:'+port
  const origin = 'http://'+host
  const prefix = origin+'/.goverun/login#'
  const code = output.split('\n').find(line => line.startsWith(prefix))?.slice(prefix.length).trim()
  if (!code || !/^[a-zA-Z0-9_-]+$/.test(code)) throw new Error('Trial did not issue a local sign-in link.')
  function visit(path, body, cookie) {
    return new Promise((resolve,reject) => {
      const headers = { host, origin }
      if (body) headers['content-length'] = Buffer.byteLength(body)
      if (cookie) headers.cookie = cookie
      const req = request({ host:loopback, port, path, headers, method:body ? 'POST' : 'GET',
        agent:false, signal:AbortSignal.timeout(15000) },res => {
        res.on('error',reject).on('end',() => resolve(res)).resume()
      })
      req.on('error',reject).end(body)
    })
  }
  const anonymous = await visit(path)
  if (anonymous.statusCode !== 401) throw new Error('Trial expected HTTP 401 before sign-in. Got '+anonymous.statusCode+'.')
  const login = await visit('/.goverun/login',code)
  const cookie = login.headers['set-cookie']?.[0]?.split(';')[0]
  if (login.statusCode !== 204 || !cookie) throw new Error('Trial sign-in failed.')
  const tables = schema?.tables ?? {}
  const mapped = Object.values(tables).some(t => t.scope === 'mapped')
  const profile = Object.keys(tables).find(name => tables[name].provision)
  const traces = []
  for (let i=0; i<(profile ? 2 : 1); i++) {
    const result = await visit(path,null,cookie)
    const trace = result.headers['x-goverun-trace']
    if (result.statusCode < 200 || result.statusCode >= 300 || !/^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/.test(trace))
      throw new Error('Trial could not verify the authenticated GET '+path+' (HTTP '+result.statusCode+'). Check the app or choose a read-only route with --probe.')
    traces.push(trace)
  }
  console.log('Anonymous request denied · signed in · GET '+path+' succeeded')
  if (!schema) return
  // Only a committed bind produces evidence. Keep both identity and row contents
  // inside the disposable database, including on an unsuccessful verification.
  const binding = query(`
    SELECT to_json(EXISTS (
      SELECT FROM governance_evidence e
      ${mapped ? `JOIN orm_identities i ON i.app_id=e.app_id AND i.user_id=e.subject
        AND i.customer_id::text=e.authority->>'customer_id'` : ''}
      ${profile ? 'JOIN :"app".:"profile" p ON p.id=i.customer_id' : ''}
      WHERE e.app_id=:'app' AND e.trace IN (:'first'::uuid, :'last'::uuid)
        AND e.kind='binding' AND e.action='pooled.bind' AND e.allowed AND e.revision IS NOT NULL
      GROUP BY e.subject,e.revision HAVING count(DISTINCT e.trace)=:'count'::int
    ))`, {app, profile:profile ?? '', first:traces[0], last:traces.at(-1), count:traces.length})
  if (binding !== true) throw new Error('Trial could not confirm a committed SQL binding'+
    (profile ? ' and the same private profile on both requests' : mapped ? ' and a linked customer' : '')+
    '. Choose a real database read with --probe and commit the transaction before responding.')
  console.log(profile ? 'Two committed SQL bindings · same private profile' : 'Committed SQL binding verified')
  if (mapped && !profile) throw new Error('Manual mapping requires a verified customer link. A synthetic link cannot verify a fresh deployment.')
  if (schema.localSamples) throw new Error('Trial used sample data. Link again without --sample to verify a fresh deployment.')
}

function clean(runtime, env, app) {
  const { GOVERUN_STATE_DIR:home, COMPOSE_PROJECT_NAME:name } = env
  const docker = args => spawnSync('docker',args,{cwd:home, env, stdio:'ignore',timeout:90000}).status
  const files = [join(runtime,'compose.yaml'),join(home,'.goverun',app,'app.yaml'),join(home,'.goverun/networks.json')]
  const config = files.filter(existsSync).flatMap(file => ['-f',file])
  const images = [name+'-app-'+app+':local']
  if (!env.GOVERUN_SQL_IMAGE) images.push(name+'-core:local',name+'-sql:local')
  if (docker(['compose','-p',name,...config,'down','-v','--remove-orphans']) !== 0 ||
      images.some(image=>docker(['image','inspect',image]) === 0 && docker(['image','rm','--no-prune',image]) !== 0))
    throw new Error('Could not clean up trial '+name+'. Its temporary state is at '+home+'.')
  rmSync(home,{recursive:true,force:true})
}

export async function withTrial(runtime, base, app, path, schema, deploy) {
  const docker = localDocker()
  const bindings = await ports(docker,base.COMPOSE_PROJECT_NAME)
  const name = 'gvrcheck'+randomBytes(10).toString('hex')
  const temp = realpathSync(tmpdir())
  if (temp === base.GOVERUN_PROJECT_DIR || temp.startsWith(base.GOVERUN_PROJECT_DIR+'/'))
    throw new Error('Keep the temporary directory outside the build context.')
  const home = mkdtempSync(join(temp,'goverun-trial-'))
  const env = { ...docker, ...bindings, ...base, GOVERUN_STATE_DIR:home, COMPOSE_PROJECT_NAME:name,
    COMPOSE_DISABLE_ENV_FILE:'1' }
  env.GOVERUN_SUBNET_PREFIX = process.env.GOVERUN_SUBNET_PREFIX ? '10.'+randomInt(64,224) : ''
  console.log('Testing a fresh local deployment in a temporary Docker project…')
  try {
    const output = deploy(env,(command,args) => {
      const result = spawnSync(command,args,{env,cwd:home,encoding:'utf8',timeout:600000})
      // Never forward application output, connection strings or one-time sign-in links.
      if (result.status !== 0) throw new Error(args[1] === 'up'
        ? 'The temporary Goverun server failed to start. Check Docker, local images and available networks.'
        : 'Trial deployment failed. Check the image, server startup, governance policy and synthetic data.')
      return result.stdout
    })
    await verifyTrial(bindings.GOVERUN_WEB_PORT,app,path,output,schema,schema && localProject(name).query)
  } finally {
    clean(runtime,env,app)
  }
  console.log('Local deployment verified · temporary project removed')
}
