import { spawnSync } from 'node:child_process'

// Use the same probe runtime as the packaged server. The two containers
// share an isolated network namespace. The app needs no shell or test SDK.
const probe = `
for (let retry=0;retry<60;retry++) {
  for (const file of ["/proc/net/tcp", "/proc/net/tcp6"]) {
    const sockets = await Bun.file(file).text().catch(() => "")
    if (sockets.split("\\n").some(row => {
      const fields = row.trim().split(/\\s+/)
      return /^0+:1F90$/.test(fields[1]) && fields[3] === "0A"
    })) process.exit(0)
  }
  await Bun.sleep(500)
}
process.exit(1)`

function docker(args, timeout=30000) {
  const result = spawnSync('docker',args,{encoding:'utf8',timeout})
  if (result.error || result.status !== 0) throw new Error('Docker '+args[0]+' failed during the startup check.')
  return result.stdout.trim()
}

export function checkStartup(directory, app, sql, core) {
  const host = (!process.env.DOCKER_CONTEXT && process.env.DOCKER_HOST) ||
    docker(['context','inspect','--format','{{.Endpoints.docker.Host}}'])
  if (!host.startsWith('unix:///')) throw new Error('Startup checks require a local Docker socket.')
  console.log('Checking container startup with no network or credentials…')
  const result = spawnSync('docker',['build','-q',directory],{encoding:'utf8',stdio:['ignore','pipe','inherit']})
  const image = result.stdout?.trim()
  if (result.status !== 0 || !/^sha256:[0-9a-f]{64}$/.test(image))
    throw new Error('Could not build the app. Check Docker and the Dockerfile.')
  const restrictions = ['--cap-drop=ALL','--security-opt=no-new-privileges','--pids-limit=256']
  const connection = sql ? ['-e','DATABASE_URL=postgresql://app@127.0.0.1:1/goverun?sslmode=disable'] : []
  if (spawnSync('docker',['image','inspect',core],{stdio:'ignore'}).status !== 0) {
    if (!core.includes('@sha256:')) throw new Error('Build the local Core image before checking from source.')
    docker(['pull',core],180000)
  }
  const id = docker(['create','--network=none',...restrictions,'--init','-e','PORT=8080','-e','GOVERUN_APP='+app,...connection,image])
  if (!/^[0-9a-f]{64}$/.test(id)) throw new Error('Unexpected Docker container ID.')
  try {
    docker(['start',id])
    docker(['run','--rm','--network=container:'+id,...restrictions,'--entrypoint','/opt/rootcx/resources/bun',core,'-e',probe],45000)
  } catch {
    throw new Error('Could not verify startup on 0.0.0.0:8080. Start HTTP before opening SQL connections. Defer pings, migrations and external calls.')
  } finally {
    docker(['rm','-fv',id])
  }
  console.log('Startup checked · port 8080 · no deployment')
}
