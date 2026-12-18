import { spawnSync } from 'node:child_process'
import { realpathSync } from 'node:fs'

// Query labels on a local engine. Do not evaluate the project's Compose
// configuration, interpolate .env, start a service, or expose a database port.
export function composeSource(directory, service, expectedProject) {
  if (!/^[a-zA-Z0-9][a-zA-Z0-9_.-]{0,127}$/.test(service))
    throw new Error('Supply the PostgreSQL Compose service name.')
  const { PATH, HOME, DOCKER_CONFIG, DOCKER_HOST, DOCKER_CONTEXT } = process.env
  const env = { PATH, HOME, DOCKER_CONFIG }
  const docker = (args, input) => {
    const result = spawnSync('docker', args, { env, input, encoding:'utf8', timeout:20000, maxBuffer:4194304 })
    if (result.status !== 0) throw new Error(input
      ? 'Cannot inspect PostgreSQL through its local socket. Check the running service, psql and catalog access.'
      : 'Cannot locate the local Compose service. Check Docker Desktop and Docker access.')
    return result.stdout.trim()
  }
  const host = (!DOCKER_CONTEXT && DOCKER_HOST) || docker([
    'context','inspect', ...(DOCKER_CONTEXT ? [DOCKER_CONTEXT] : []), '--format','{{.Endpoints.docker.Host}}'
  ])
  if (!host.startsWith('unix:///')) throw new Error('Compose inspection requires a local Docker socket.')
  env.DOCKER_HOST = host
  const root = realpathSync(directory)
  const format = '{{.ID}}\t{{.Label "com.docker.compose.project"}}\t{{.Label "com.docker.compose.project.working_dir"}}'
  const candidates = docker(['ps','--no-trunc','--filter','label=com.docker.compose.service='+service,'--format',format])
    .split('\n').map(line => line.split('\t')).filter(([id,project,dir]) => {
      if (!/^[0-9a-f]{64}$/.test(id) || !/^[a-z0-9][a-z0-9_-]*$/.test(project)
          || (expectedProject && project !== expectedProject) || !dir?.startsWith('/')) return false
      try { return realpathSync(dir) === root } catch { return false }
    })
  if (candidates.length !== 1)
    throw new Error('Expected exactly one running '+service+' service in this project. Check the project directory and local development stack.')
  const [[id, project]] = candidates
  return {
    service, project,
    inspect(schema, query) {
      // Only select the local database configured inside this container.
      // No interpolated host values or credentials in the shell program.
      const cmd = `
        user=\${POSTGRES_USER:-postgres}
        database=\${POSTGRES_DB:-$user}
        case "$user$database" in *[!A-Za-z0-9_.-]*) exit 1 ;; esac
        exec env -i PATH="$PATH" PGPASSWORD="\${POSTGRES_PASSWORD:-}" PGCONNECT_TIMEOUT=5 \
          psql -XqAtw -h /var/run/postgresql -U "$user" -d "$database" -v ON_ERROR_STOP=1 -v "source=$1"
      `
      return JSON.parse(docker(['exec','-i',id,'sh','-ec',cmd,'goverun',schema], query))
    }
  }
}
