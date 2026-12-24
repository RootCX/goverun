import { executable } from './platform.mjs'
import { copyFileSync, existsSync, mkdirSync, statSync } from 'node:fs'
import { spawnSync } from 'node:child_process'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { ask, choose, confirm, interactive } from './prompts.mjs'
import { coreOrigin } from './remote.mjs'
import { directoryId, appId } from './local.mjs'
import { projectLink } from './project.mjs'
import { policy } from './schema.mjs'
import { signedIn, accountFile, activateLocalMember, localAdministrator } from './accounts.mjs'
import { launcher, safe } from './display.mjs'

export function nextSteps(id) {
  console.log('Open this app     '+launcher+' login '+id)
  console.log('Inspect access    '+launcher+' access '+id)
  console.log('View activity     '+launcher+' audit '+id)
}

const choices = [
  ['Explore governance', 'Test permissions with Expenses'],
  ['Deploy an existing app', 'Connect your own project'],
  ['Finish setup', 'Return to the terminal'],
]

export async function welcome({run,root,version}) {
  console.log('Welcome to Goverun')
  const path = await choose('What would you like to do?',[
    ['Try Goverun locally','Start Goverun on this computer with Docker Compose.'],
    ['Connect to your organization','Sign in or accept an invitation.'],
    ['Install Goverun for your team','Use Helm on an existing Kubernetes or OpenShift cluster.']
  ])
  if (path<0) return
  if (process.env.GOVERUN_TOKEN) throw new Error('Use an interactive session without GOVERUN_TOKEN.')
  if (path===0) return run(['up'],{fromWelcome:true})
  if (path===1) return company(run)
  const { install } = await import('./install.mjs')
  return install({run,root,version})
}

export async function firstDeploy(run) {
  if (process.env.GOVERUN_SERVER) return company(run)
  const path=await choose('Where do you want to deploy?',[
    ['Your organization','Sign in and build the current Git commit on your company server.'],
    ['This computer','Use Docker and your local Goverun installation.']
  ])
  if (path===0) return company(run)
  if (path===1) return run(['deploy','--local'])
}

export async function resumeDeploy(run,target) {
  if (await signedIn(coreOrigin(target.server))) return true
  console.log('Sign in to deploy '+target.app+' to '+target.server+'.')
  const method=await choose('How would you like to sign in?',[
    ['Passkey or company sign-in'],['Authenticator app']
  ])
  if (method<0) return false
  await run(['login','--server',target.server,...(method===1?['--totp']:[])])
  return confirm('Deploy '+target.app+' to '+target.server+' now?')
}

async function company(run) {
  let origin
  const configured=process.env.GOVERUN_SERVER && coreOrigin(process.env.GOVERUN_SERVER).origin
  for (;;) {
    const url = await ask('Organization URL',configured)
    if (!url) return
    try {
      origin = coreOrigin(url).origin
      if (configured && origin!==configured)
        throw new Error('Unset GOVERUN_SERVER to select another organization.')
    } catch (error) {
      if (configured) throw error
      console.error('Enter the server address, for example https://goverun.example.com.')
      continue
    }
    break
  }
  const action = await choose('How would you like to connect?',[
    ['Sign in','Use your passkey or company sign-in.'],
    ['Accept an invitation','Use a private code from your administrator.'],
    ['Use an authenticator app','Sign in with a password and a time-based code.']
  ])
  if (action<0) return
  await run([action===1?'activate':'login','--server',origin,...(action===2?['--totp']:[])])
  if (action===1) console.log('Wait for your administrator to grant deployment access before sending your code.')
  const git = executable('git',true)
  if (!git || !statSync('Dockerfile',{throwIfNoEntry:false})?.isFile() ||
      spawnSync(git,['rev-parse','--is-inside-work-tree'],{encoding:'utf8'}).stdout?.trim()!=='true') {
    console.log('Commit a Dockerfile for port 8080, then run '+launcher+' deploy from your Git checkout.')
    return
  }
  const linked = projectLink('.')
  if (linked && linked.server!==origin)
    throw new Error('This directory is linked to '+linked.server+'. Check '+launcher+' link before switching servers.')
  if (!linked) {
    if (!await confirm('Link '+safe(process.cwd())+' to '+origin+'?')) return
    const name=policy('.')?.appId ?? directoryId(process.cwd())
    let app
    for (;;) {
      const input=await ask('App ID from your administrator',name)
      try { app=appId(input); break } catch (error) { console.error(error.message) }
    }
    await run(['link','--server',origin,'--app',app])
  } else console.log('Linked to '+linked.app+' on '+origin+'.')
  const target=projectLink('.')
  if (!target || target.server!==origin) throw new Error('The project link changed. Check '+launcher+' link.')
  if (target.repository) return console.log('Run '+launcher+' deploy to use the image from '+target.repository+'.')
  console.log('Goverun uploads committed files, including those in .dockerignore. Check for secrets before sending.')
  if (await confirm('Deploy '+target.app+' to '+origin+' now?')) {
    return run(['deploy'],{confirmed:target})
  } else console.log('When ready, run '+launcher+' deploy from this directory.')
}

function connect() {
  console.log(`Connect your app with a coding agent

1. Install the skill. Your agent needs the goverun command on its PATH.${launcher === 'npx goverun' ? '\n   npm install -g goverun' : ''}
   npx skills add "$(npm root -g)/goverun" -g

2. Start a new agent session in your project and ask
   "Use the Goverun skill to connect my existing app."

3. Review the changes and access rules. After the trial passes, run
   goverun deploy --local
   goverun ps`)
}

async function developer(run) {
  console.log('Enter your project path, or use . for the current directory.')
  console.log('Press Enter to connect your app with a coding agent.')
  let dir
  for (;;) {
    const path = await ask('App directory')
    if (!path) return connect()
    dir = resolve(path.startsWith('~/') ? join(homedir(),path.slice(2)) : path)
    if (statSync(dir,{throwIfNoEntry:false})?.isDirectory()) break
    console.error('Directory not found. Try another path.')
  }
  if (!existsSync(join(dir,'Dockerfile'))) {
    console.log('No Dockerfile in '+safe(dir)+'. Your files are unchanged.\n')
    return connect()
  }
  const orm = existsSync(join(dir,'governance.json'))
  if (!orm && !existsSync(join(dir,'manifest.json')))
    console.log('HTTP access only. For PostgreSQL row policies, use the skill before deploying.')
  const probe = orm ? await ask('Read-only path that queries PostgreSQL (default /)') : ''
  console.log('Goverun will build and run '+safe(dir)+' in a temporary Docker project.')
  console.log('Your server must listen on 0.0.0.0:8080. Only run code you trust locally.')
  if (!await confirm('Run a local trial?')) return connect()
  const cwd = process.cwd()
  try {
    process.chdir(dir)
    await run(['check','--trial',...(probe ? ['--probe',probe] : [])])
    if (await confirm('Deploy to this local server?')) await run(['deploy','--local'])
    else console.log('To deploy later, run '+launcher+' deploy --local in the app directory.')
  } finally { process.chdir(cwd) }
}

async function explore(run, options) {
  console.log('\n1. Open Expenses and add a train ticket for €42. Keep the tab open.')
  await run(['login','expenses'])
  console.log('\n2. Compare what another employee can see. Use a second address you control.')
  console.log('The account stays in your local organization. The CLI stays signed in as administrator.')
  let email
  for (;;) {
    email = (await ask('Second email (Enter to skip)')).toLowerCase()
    if (!email) return
    if (/^[a-z0-9][a-z0-9._+-]*@[a-z0-9.-]+$/.test(email)) break
    console.error('Enter a valid email address.')
  }
  if (!await confirm('Create '+email+' and grant read access to Expenses?')) return
  const open = await activateLocalMember(email, options)
  const grant = async role => {
    console.log('  '+launcher+' access expenses '+role+' '+email)
    await run(['access','expenses',role,email])
  }
  await grant('viewer')
  console.log('\nOpen this link in a private window. The train ticket should be hidden.')
  console.log('Try to add a taxi receipt for €15.50. The database should refuse the write.')
  await open('expenses')
  if (await confirm('Allow '+email+' to save their own expenses?')) {
    await grant('editor')
    console.log('Try the same receipt again in the private window. No redeploy needed.')
  }
  if (await confirm('Revoke access to Expenses for '+email+'?')) {
    await grant('none')
    await ask('Refresh the private window. Expect access denied. Press Enter to inspect the audit log')
  } else console.log('Access remains active. To revoke it, run '+launcher+' access expenses none '+email)
  console.log('\n3. Review the activity recorded by Goverun.')
  console.log('  '+launcher+' audit expenses --user '+email)
  await run(['audit','expenses','--user',email])
  console.log('Review role changes with '+launcher+' users audit.')
}

async function example({root,bundled,state,run,setupOptions={}}) {
  const dest = resolve('expenses')
  if (existsSync(join(state,'.goverun/expenses/app.yaml')))
    throw new Error('This server already has an Expenses deployment. Check it with '+launcher+' describe expenses.')
  if (existsSync(dest)) throw new Error('The expenses directory already exists. Run '+launcher+' example expenses in a new directory.')
  if (!existsSync(accountFile(state))) throw new Error('Set up your local organization with '+launcher+' up first.')
  await localAdministrator()
  const src = join(root,bundled ? 'templates' : '../examples','expenses')
  mkdirSync(dest,{mode:0o700})
  for (const file of ['manifest.json','app.py','index.html','Dockerfile','.dockerignore'])
    copyFileSync(join(src,file),join(dest,file))
  console.log('Created '+safe(dest)+' · Python, SQLAlchemy and PostgreSQL')
  await run(['deploy','--local',dest])
  if (interactive()) await explore(run,setupOptions)
}

export async function guide(context, direct = false) {
  if (direct) return example(context)
  if (!interactive()) {
    console.log('Explore governance with '+launcher+' example expenses. Run '+launcher+' guide in a terminal for more options.')
    return
  }
  switch (await choose('What would you like to do locally?',choices)) {
    case 0:
      if (await confirm('Create ./expenses and deploy it locally?')) return example(context)
      break
    case 1: return developer(context.run)
  }
  console.log('Run '+launcher+' guide to come back.')
}
