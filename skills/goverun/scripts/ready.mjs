// Run from the app root. Intentionally start separate CLI processes with
// the developer's default profile, even if the agent used a private sandbox.
import { spawnSync } from 'node:child_process'
import { existsSync, readFileSync, realpathSync } from 'node:fs'
import { delimiter, isAbsolute, join, relative, sep } from 'node:path'
import { parseArgs } from 'node:util'

function verify() {
  const {values} = parseArgs({options:{
    app:{type:'string'}, compose:{type:'string'}, link:{type:'boolean'}, sample:{type:'string'}, probe:{type:'string'}
  }})
  if (values.compose !== undefined && (!values.compose || values.link))
    throw new Error('Choose a Compose service or --link for a loopback URL.')
  if (values.app !== undefined && !/^[a-z][a-z0-9_-]{0,30}$/.test(values.app))
    throw new Error('Use a lowercase app ID starting with a letter.')
  const link = values.link || values.compose !== undefined
  if (values.sample !== undefined)
    throw new Error('Verify a fresh deployment without --sample. Sample rows do not transfer to the signed deployment.')
  if (values.app !== undefined && (link || existsSync('governance.json') || existsSync('manifest.json')))
    throw new Error('Use the app ID declared in the project.')
  if (link && !existsSync('governance.json')) throw new Error('Prepare the app policy before linking.')
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !/^(GOVERUN_|COMPOSE_)/i.test(key)))
  const windows = process.platform==='win32'
  // Run npm's installed JS entry point directly. Never interpret arguments in cmd.exe.
  const cli = process.env.PATH?.split(delimiter).filter(dir=>dir && isAbsolute(dir))
    .map(dir=>join(dir,windows ? 'node_modules/goverun/bin.mjs' : 'goverun')).find(existsSync)
  const path = cli && relative(realpathSync('.'),realpathSync(cli))
  if (!path || !(isAbsolute(path) || path.startsWith('..'+sep)))
    throw new Error('Use an installed Goverun CLI outside the app directory.')
  const run = (args,options) => windows ? spawnSync(process.execPath,[cli,...args],options) : spawnSync(cli,args,options)
  const help = run(['--help'],{env,encoding:'utf8'})
  if (help.status !== 0 || !help.stdout.includes('goverun check --trial') || !help.stdout.includes('committed ORM bindings'))
    throw new Error('Update the installed Goverun CLI to a version that checks committed ORM bindings.')
  if (link) {
    const args = ['inspect','--link']
    if (values.compose) args.push('--compose',values.compose)
    const source = values.link ? {GOVERUN_DEV_DATABASE_URL:process.env.GOVERUN_DEV_DATABASE_URL} : {}
    if (run(args,{env:{...env,...source},stdio:'inherit'}).status !== 0)
      throw new Error('Local deployment has not been verified.')
  }
  const tables = existsSync('governance.json')
    ? Object.values(JSON.parse(readFileSync('governance.json','utf8')).tables ?? {}) : null
  const automatic = tables?.some(t => t.provision)
  if (!automatic && tables?.some(t => t.scope === 'mapped'))
    throw new Error('A manual profile needs a verified identity link. A fresh deployment cannot verify that link.')
  const args = ['check','--trial']
  if (values.app !== undefined) args.push('--app',values.app)
  if (values.probe !== undefined) args.push('--probe',values.probe)
  const trial = run(args,{env,encoding:'utf8',stdio:['ignore','pipe','inherit']})
  const done = 'Local deployment verified · temporary project removed'
  const lines = trial.stdout?.trimEnd().split('\n') ?? []
  for (const line of lines) if (!line.includes('Local deployment verified')) console.log(line)
  const required = automatic ? 'Two committed SQL bindings · same private profile' : 'Committed SQL binding verified'
  if (trial.status !== 0 || lines.at(-1) !== done || (tables && !lines.includes(required)))
    throw new Error('Local deployment has not been verified.')
  // A disposable trial uses its own identity. Separately check the actual CLI
  // profile without printing account details or changing the user's session.
  const account = run(['whoami','--json'],{env,encoding:'utf8',timeout:25000})
  let profile
  if (account.status === 0) {
    try { profile = JSON.parse(account.stdout) } catch { /* Treat invalid output as unverified. */ }
  }
  if (typeof profile?.canDeployLocally !== 'boolean') {
    console.log('Trial passed. Local access unverified. Run goverun up or sign in with goverun login.')
    return
  }
  if (!profile.canDeployLocally) {
    console.log('Trial passed. A local administrator must sign in before deployment.')
    return
  }
  console.log(done)
  const target = run(['link'],{env,encoding:'utf8'})
  const local = target.status === 0 && target.stdout.trim() === 'No company deployment link.' ? '' : ' --local'
  console.log('Local administrator verified. Run goverun deploy'+local+(values.app === undefined ? '' : ' --app '+values.app))
}

try { verify() } catch (error) {
  console.error(error.message)
  process.exitCode = 1
}
