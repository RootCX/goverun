// Run from the app root. Intentionally start separate CLI processes with
// the developer's default profile, even if the agent used a private sandbox.
import { spawnSync } from 'node:child_process'
import { existsSync, realpathSync } from 'node:fs'
import { delimiter, isAbsolute, join, sep } from 'node:path'
import { parseArgs } from 'node:util'

function verify() {
  const {values} = parseArgs({options:{
    compose:{type:'string'}, link:{type:'boolean'}, sample:{type:'string'}, probe:{type:'string'}
  }})
  if (values.compose !== undefined && (!values.compose || values.link))
    throw new Error('Choose a Compose service or --link for a loopback URL.')
  const link = values.link || values.compose !== undefined
  if (values.sample !== undefined && (!link || !values.sample))
    throw new Error('Supply a synthetic sample file when linking the development database.')
  if (link && !existsSync('governance.json')) throw new Error('Prepare the app policy before linking.')
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !/^(GOVERUN_|COMPOSE_)/.test(key)))
  const root = realpathSync('.')+sep
  const cli = env.PATH?.split(delimiter).map(dir => join(dir,'goverun')).find(existsSync)
  if (!cli || !isAbsolute(cli) || realpathSync(cli).startsWith(root))
    throw new Error('Use an installed Goverun CLI outside the app directory.')
  const help = spawnSync(cli,['--help'],{env,encoding:'utf8'})
  if (help.status !== 0 || !help.stdout.includes('goverun check --trial'))
    throw new Error('Update the installed Goverun CLI to a version with check --trial.')
  function run(args, extra = {}) {
    const child = spawnSync(cli,args,{env:{...env,...extra},stdio:'inherit'})
    if (child.status !== 0) throw new Error('Local deployment has not been verified.')
  }
  if (link) {
    const args = ['inspect','--link']
    if (values.compose) args.push('--compose',values.compose)
    if (values.sample) args.push('--sample',values.sample)
    run(args,values.link ? {GOVERUN_DEV_DATABASE_URL:process.env.GOVERUN_DEV_DATABASE_URL} : {})
  }
  const args = ['check','--trial']
  if (values.probe !== undefined) args.push('--probe',values.probe)
  run(args)
}

try { verify() } catch (error) {
  console.error(error.message)
  process.exitCode = 1
}
