import { spawnSync } from 'node:child_process'
import { existsSync, lstatSync, readFileSync, readdirSync, realpathSync, rmdirSync, rmSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { createInterface } from 'node:readline/promises'
import { parseArgs } from 'node:util'
import { accountFile, localOrigin } from './accounts.mjs'
import { inputPrompt } from './display.mjs'
import { localDocker } from './local.mjs'
import { sessionFile } from './remote.mjs'

async function confirmReset(project) {
  if (!process.stdin.isTTY || !process.stderr.isTTY)
    throw new Error('Reset requires confirmation. Run goverun down -v in a terminal or add --yes to erase local data.')
  console.error('This permanently deletes the local organization, accounts, apps, data and audit history.')
  console.error('Your source files and development databases stay intact.')
  const prompt = createInterface({input:process.stdin,output:process.stderr})
  try {
    const answer = await prompt.question(inputPrompt('Reset '+project+' [y/N]'))
    return /^(y|yes)$/i.test(answer.trim())
  } finally { prompt.close() }
}

function checkDirectory(dir) {
  const stat = lstatSync(dir,{throwIfNoEntry:false})
  if (stat && !stat.isDirectory()) throw new Error('Expected a local directory. Refusing to follow a link.')
  return !!stat
}

function clearProfile(dir,apps,session) {
  for (const app of apps) {
    const folder = join(dir,app)
    if (!checkDirectory(folder)) continue
    for (const name of ['app.yaml','password','start.log']) rmSync(join(folder,name),{force:true})
    if (!readdirSync(folder).length) rmdirSync(folder)
  }
  rmSync(session,{force:true})
  for (const name of ['networks.json','start.log','bootstrap.key','accounts.json'])
    rmSync(join(dir,name),{force:true})
}

export function checkInstallation(runtime,state,project) {
  if (!/^[a-z0-9][a-z0-9_-]*$/.test(project)) throw new Error('Invalid local project name.')
  const file = accountFile(state)
  const dir = dirname(file)
  checkDirectory(dir)
  const native = existsSync(file)
  let config = {}
  if (native) {
    // A JSON parse error may include part of a secret from the profile.
    try {
      if (!lstatSync(file).isFile()) throw new Error()
      config = JSON.parse(readFileSync(file,'utf8'))
    } catch { throw new Error('Cannot read the local account profile. Check accounts.json and retry.') }
  }
  const profile = config['x-goverun']
  const mismatch = 'Docker project '+project+' does not match this local profile. Check your Docker context, Goverun project, home and ports.'
  if (profile && (profile.project!==project || profile.origin!==localOrigin())) throw new Error(mismatch)

  const env = {...localDocker(),COMPOSE_DISABLE_ENV_FILE:'1'}
  function docker(args,input) {
    const result = spawnSync('docker',args,{cwd:runtime,env,input,encoding:'utf8',timeout:120000})
    if (result.status!==0) throw new Error('Could not complete the local Docker command. Check Docker and retry. Local credentials were kept.')
    return result.stdout.trim()
  }
  const containers = () => docker(['ps','-a','--filter','label=com.docker.compose.project='+project,
    '--format','{{.ID}} {{.Label "com.docker.compose.project.config_files"}}'])
  const volume = () => docker(['volume','ls','--filter','name=^'+project+'_postgres-data$','--format',
    '{{.Name}} {{.Label "com.docker.compose.project"}} {{.Label "com.docker.compose.volume"}} {{.Label "io.goverun.profile"}}'])
  const compose = join(runtime,'compose.yaml')
  const expected = realpathSync(native ? file : compose)
  for (const row of containers().split('\n').filter(Boolean)) {
    const paths = row.slice(row.indexOf(' ')+1).split(',')
    if (!paths.some(path=>existsSync(path) && realpathSync(path)===expected)) throw new Error(mismatch)
  }
  const db = volume()
  const label = config.volumes?.['postgres-data']?.labels?.['io.goverun.profile']
  if (db && db!==[project+'_postgres-data',project,'postgres-data',label].join(' ').trim()) throw new Error(mismatch)
  // Before the first successful setup the database may not exist yet.
  if (native && !db && !existsSync(join(dir,'bootstrap.key'))) throw new Error(mismatch)
  return {docker,containers,volume,compose,host:env.DOCKER_HOST}
}

export async function down(args,runtime,state,project) {
  const {values:{volumes,yes}} = parseArgs({args,options:{
    volumes:{type:'boolean',short:'v'},yes:{type:'boolean',short:'y'}
  }})
  if (yes && !volumes) throw new Error('Use --yes only with goverun down -v.')
  const file = accountFile(state)
  const dir = dirname(file)
  const nothing = 'No local installation to remove. Run goverun up to start.'
  if (!checkDirectory(dir)) return console.log(nothing)
  const apps = readdirSync(dir,{withFileTypes:true}).filter(entry =>
    entry.isDirectory() && /^[a-z][a-z0-9_]{0,30}$/.test(entry.name) &&
    ['app.yaml','password'].some(name=>existsSync(join(dir,entry.name,name)))
  ).map(entry=>entry.name)
  const native = existsSync(file)
  if (!native && !apps.length && !existsSync(join(dir,'start.log')) && !existsSync(join(dir,'bootstrap.key')))
    return console.log(nothing)
  const {docker,containers,volume,compose} = checkInstallation(runtime,state,project)
  const session = sessionFile(new URL(localOrigin()))
  if (volumes) {
    checkDirectory(dirname(session))
    if (!yes && !await confirmReset(project)) return console.log('Cancelled. Nothing changed.')
  }

  // Only the built-in Compose file may declare volumes. Include app networks
  // without loading app overrides or credentials into the teardown command.
  const networks = Object.fromEntries(apps.map(app=>['net-'+app.replaceAll('_','-'),{}]))
  const overlay = JSON.stringify({networks,services:{core:{networks}}})
  console.log('Stopping Goverun…')
  docker(['compose','-p',project,'-f',compose,'-f','-','down','--remove-orphans',...(volumes?['--volumes']:[])],overlay)
  // Compose can report success when a volume is still in use.
  if (containers() || (volumes && volume()))
    throw new Error('Local resources are still in use. Local credentials were kept. Close other containers and retry.')
  if (!volumes) return console.log('Local data kept. Run goverun up to resume.')
  clearProfile(dir,apps,session)
  console.log('Local installation reset. Run goverun up to start fresh.')
}
