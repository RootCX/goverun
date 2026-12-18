import { spawnSync } from 'node:child_process'
import { randomBytes, randomInt } from 'node:crypto'
import { existsSync, mkdtempSync, realpathSync, rmSync } from 'node:fs'
import { request } from 'node:http'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const loopback = '127.0.0.1'

function localDocker() {
  const { PATH, HOME, DOCKER_CONFIG, DOCKER_CONTEXT, DOCKER_HOST } = process.env
  const env = { PATH, HOME, DOCKER_CONFIG }
  const host = (!DOCKER_CONTEXT && DOCKER_HOST) || spawnSync('docker',
    ['context','inspect',...(DOCKER_CONTEXT ? [DOCKER_CONTEXT] : []),'--format','{{.Endpoints.docker.Host}}'],
    { env, encoding:'utf8', timeout:10000 }).stdout?.trim()
  if (!host?.startsWith('unix:///')) throw new Error('A trial requires a local Docker socket.')
  return { ...env, DOCKER_HOST:host }
}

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
        const current = spawnSync('docker',['ps','--filter','label=com.docker.compose.project='+project,
          '--filter','label=com.docker.compose.service=core','--format','{{.Ports}}'],{env, encoding:'utf8',timeout:10000})
        if (current.status !== 0 || !current.stdout.includes(loopback+':'+port+'->'+target+'/tcp'))
          throw new Error('Local port '+port+' is already in use outside this Goverun project.')
      }
    }
    return { GOVERUN_CORE_PORT:await bind(0), GOVERUN_WEB_PORT:await bind(0) }
  } finally {
    for (const server of servers) server.close()
  }
}

async function verify(port, app, path, output) {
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
  const result = await visit(path,null,cookie)
  if (result.statusCode < 200 || result.statusCode >= 300 || !result.headers['x-goverun-trace'])
    throw new Error('Trial could not verify the authenticated GET '+path+' (HTTP '+result.statusCode+'). Check the app or select its main page with --probe.')
  console.log('Anonymous request denied · signed in · GET '+path+' returned HTTP '+result.statusCode)
}

function clean(runtime, env, app) {
  const { GOVERUN_STATE_DIR:home, COMPOSE_PROJECT_NAME:name } = env
  const docker = args => spawnSync('docker',args,{cwd:home, env, stdio:'ignore',timeout:90000}).status
  const files = [join(runtime,'compose.yaml'),join(home,'.goverun',app,'app.yaml'),join(home,'.goverun/networks.json')]
  const config = files.filter(existsSync).flatMap(file => ['-f',file])
  const image = name+'-app-'+app+':local'
  if (docker(['compose','-p',name,...config,'down','-v','--remove-orphans']) !== 0 ||
      (docker(['image','inspect',image]) === 0 && docker(['image','rm','--no-prune',image]) !== 0))
    throw new Error('Could not clean up trial '+name+'. Its temporary state is at '+home+'.')
  rmSync(home,{recursive:true,force:true})
}

export async function withTrial(runtime, base, app, path, deploy) {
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
    await verify(bindings.GOVERUN_WEB_PORT,app,path,output)
  } finally {
    clean(runtime,env,app)
  }
  console.log('Local deployment verified · temporary project removed')
}
