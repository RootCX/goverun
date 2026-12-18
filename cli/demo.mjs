import { mounts } from './mounts.mjs'
import { spawn, spawnSync } from 'node:child_process'
import { createHmac, randomBytes } from 'node:crypto'
import { existsSync, mkdirSync, readFileSync, unlinkSync, writeFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const runtime = fileURLToPath(new URL('./runtime/', import.meta.url))
const usage = 'Usage: goverun demo [--no-open] | goverun demo stop | goverun demo reset'

function open(url) {
  const cmd = process.platform === 'darwin' ? 'open' : process.platform === 'win32' ? 'explorer.exe' : 'xdg-open'
  const child = spawn(cmd, [url], { detached: true, stdio: 'ignore' })
  child.on('error', () => console.log('Open the link above in your browser.'))
  child.unref()
}

export function demo(args) {
  const [action] = args
  if (args.length > 1 || (args.length && !['--no-open', 'stop', 'reset'].includes(action))) {
    if (args.length === 1 && ['--help', '-h'].includes(action)) return console.log(usage)
    throw new Error(usage)
  }
  if (!existsSync(join(runtime, 'images.json'))) throw new Error('Use the packaged CLI to run the Playground.')
  const home = resolve(process.env.GOVERUN_HOME || join(homedir(), '.goverun'))
  const file = join(home, 'playground.key')
  const manage = action === 'stop' || action === 'reset'
  if (!existsSync(file)) {
    if (manage) return console.log('No playground to manage.')
    mkdirSync(home, { recursive: true, mode: 0o700 })
    writeFileSync(file, randomBytes(32).toString('hex'), { mode: 0o600, flag: 'wx' })
  }
  const key = readFileSync(file, 'utf8')
  if (!/^[a-f0-9]{64}$/.test(key)) throw new Error('Invalid playground key at ' + file)
  const derive = (purpose) => createHmac('sha256', key).update(purpose).digest('hex')
  const project = 'goverun-demo-' + derive('project').slice(0, 16)
  const env = {
    ...process.env,
    GOVERUN_MOUNTS: mounts(runtime, home),
    COMPOSE_DISABLE_ENV_FILE: '1',
    PLAY_SQL_PASSWORD: derive('database'),
    PLAY_KEY: derive('browser'),
    PLAY_SQL_IMAGE: JSON.parse(readFileSync(join(runtime, 'images.json'))).sql,
  }
  delete env.GOVERUN_DEV_DATABASE_URL
  delete env.GOVERUN_TOKEN
  delete env.GOVERUN_WEB_PORT
  delete env.GOVERUN_CORE_PORT
  delete env.COMPOSE_FILE
  delete env.COMPOSE_ENV_FILES
  const docker = (...args) => {
    const result = spawnSync('docker', args, { cwd: runtime, env, encoding: 'utf8', maxBuffer: 8 * 1024 * 1024 })
    if (result.error?.code === 'ENOENT') throw new Error('Install Docker with Compose 2.33.1+ and retry.')
    if (result.error) throw result.error
    if (result.status !== 0)
      throw new Error(
        result.stderr.trim().split('\n').slice(-14).join('\n') +
          '\nCheck that Docker is running with Compose 2.33.1+.'
      )
    return result.stdout.trim()
  }
  const endpoint =
    (!env.DOCKER_CONTEXT && env.DOCKER_HOST) ||
    docker('context', 'inspect', '--format', '{{.Endpoints.docker.Host}}')
  if (!/^(unix|npipe):\/\//.test(endpoint)) throw new Error('Select a local Docker context for the playground.')
  const compose = (...cmd) =>
    docker('compose', '-p', project, '-f', 'compose.yaml', '-f', 'playground/compose.yaml', ...cmd)
  if (action === 'stop') {
    compose('stop')
    return console.log('Playground stopped. Run npx goverun demo to resume.')
  }
  if (action === 'reset') {
    compose('down', '--volumes')
    unlinkSync(file)
    return console.log('Playground data removed. Run npx goverun demo to start fresh.')
  }
  console.log('Goverun Playground · local demo with sample data')
  console.log('Try Expenses as Léa and Paul. Ask the Finance Agent to approve a receipt on Sarah’s behalf.')
  console.log('Test accounts · Léa, Paul and Sarah. No sign-up or AI key needed.')
  console.log('Starting Docker and building the Next.js app… The first run may take a few minutes.')
  compose('up', '--build', '--wait', '--wait-timeout', '120', '--quiet-pull')
  const address = compose('port', 'operator', '8080')
  if (!/^127\.0\.0\.1:\d+$/.test(address)) throw new Error('Expected a loopback-only playground.')
  const url = 'http://' + address + '/#' + env.PLAY_KEY
  console.log('\nOpen your private playground link\n' + url)
  console.log('\nPause   npx goverun demo stop\nErase   npx goverun demo reset')
  if (!action) open(url)
}
