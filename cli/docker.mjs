import { spawnSync } from 'node:child_process'
import { clientEnv, executable, windows } from './platform.mjs'

export function runDocker(args, options) {
  return spawnSync(executable('docker'),args,options)
}

// Docker Desktop exposes a local named pipe on Windows. Do not accept
// arbitrary pipe paths, network shares or contexts backed by TCP/SSH.
export function isLocalEngine(host, platform = process.platform) {
  if (typeof host !== 'string' || /[\r\n\0]/.test(host)) return false
  if (platform === 'win32')
    return /^npipe:\/{4}\.\/pipe\/(?:docker_engine|dockerDesktopLinuxEngine|docker_engine_linux)$/.test(host)
  return host.startsWith('unix:///')
}

export function localDocker() {
  const { DOCKER_CONTEXT, DOCKER_HOST } = process.env
  const env = clientEnv()
  const options = {env,encoding:'utf8',timeout:10000}
  let host = !DOCKER_CONTEXT && DOCKER_HOST
  if (!host) {
    const result = runDocker(['context','inspect',...(DOCKER_CONTEXT ? [DOCKER_CONTEXT] : []),
      '--format','{{.Endpoints.docker.Host}}'], options)
    if (result.status===0) host = result.stdout.trim()
  }
  if (!isLocalEngine(host)) throw new Error('Goverun requires a local Docker socket. Start Docker and select a local context.')
  env.DOCKER_HOST = host
  if (windows) {
    const info = runDocker(['info','--format','{{.OSType}}'],options)
    if (info.status !== 0 || info.stdout.trim()!=='linux')
      throw new Error('Start Docker Desktop and switch to Linux containers.')
  }
  return env
}
