import { existsSync, readFileSync } from 'node:fs'
import { basename } from 'node:path'
import { parseArgs } from 'node:util'
import { access, activity, description, localProject } from './local.mjs'
import { accessList, auditList, describe, listApps } from './display.mjs'
import { companyView } from './company.mjs'

const guides = {
  ps: 'goverun ps [-a | --all] [--json]\n\nList apps and service status. Include stopped apps with -a.\nRegistered means Core has a workload. Running requires observed replica status on Kubernetes.',
  logs: 'goverun logs [APP] [-f | --follow] [--tail LINES]\n\nShow the last 80 lines of app output. Use -f to follow new lines.',
  describe: 'goverun describe [APP] [--json]\n\nSee the deployment, services, data scopes and row security.',
  access: 'goverun access [APP] [--user USER] [--json]\n\nList accounts or inspect one account’s grants.\nSet access with goverun access APP viewer|editor|editor-delete|none EMAIL.',
  audit: 'goverun audit [APP] [--changes | --denied | --requests] [--user USER] [--since 1h] [--limit 20] [--json]\n\n'+
    'Show recent activity, newest first. Times are local. Use --since with m, h or d.\n'+
    '--changes      Committed changes only\n--denied       Denied decisions and HTTP 401/403 responses\n'+
    '--requests     All recorded HTTP responses\n--trace UUID   Inspect a request and its direct children\n\n'+
    'Examples\n  goverun audit --user paul@example.com --since 1h\n  goverun audit shop --changes -n 10\n\nFor paginated evidence, use goverun audit --server URL --app ID [--trace UUID] [--after ID] [--json].'
}

export function consoleHelp(command) {
  return guides[command]+'\n\nCompany server   --server URL or GOVERUN_SERVER. Sign in with goverun login --server URL.'+
    '\nAutomation       --token-file PATH or GOVERUN_TOKEN. Use an email or UUID for --user.'+(command === 'ps' ? '' : '\n\nOmit APP inside the app directory.')
}

const json = {type:'boolean'}
const user = {type:'string'}
const options = {
  ps:{json,all:{type:'boolean',short:'a'}},
  logs:{follow:{type:'boolean',short:'f'},tail:{type:'string',short:'n'}},
  describe:{json},
  access:{json,user},
  audit:{json,user,changes:{type:'boolean'},denied:{type:'boolean'},requests:{type:'boolean'},trace:{type:'string'},
    limit:{type:'string',short:'n'},since:{type:'string'}}
}

function currentApp(remote) {
  for (const file of ['governance.json','manifest.json']) {
    if (!existsSync(file)) continue
    let id
    try { id = JSON.parse(readFileSync(file,'utf8')).appId } catch {}
    if (typeof id !== 'string') throw new Error('Missing appId in '+file+'. Pass an app name explicitly.')
    return id
  }
  if (remote) throw new Error('Pass an app name or run inside an app with governance.json or manifest.json.')
  const name = basename(process.cwd())
  if (!/^[a-z][a-z0-9_-]{0,30}$/.test(name)) throw new Error('Specify an app name or run goverun ps -a to list apps.')
  return name
}

function filters({limit='20',since,changes,denied,requests,trace='',user=''}) {
  if (!/^[1-9]\d{0,2}$/.test(limit) || Number(limit)>200) throw new Error('Choose a limit between 1 and 200.')
  if ([changes,denied,requests].filter(Boolean).length>1) throw new Error('Choose one filter, --changes, --denied or --requests.')
  if (trace && !/^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i.test(trace))
    throw new Error('Copy the full trace UUID from goverun audit --json.')
  let seconds = 0
  if (since !== undefined) {
    const m = /^([1-9]\d{0,4})([mhd])$/.exec(since)
    if (!m) throw new Error('Use --since with a duration such as 30m, 1h or 7d.')
    seconds = Number(m[1])*({m:60,h:3600,d:86400})[m[2]]
    if (seconds > 2147483647) throw new Error('Choose a shorter time range.')
  }
  return {count:limit,seconds,who:user,trace:trace.toLowerCase(),mode:changes ? 'changes' : denied ? 'denied' : requests ? 'requests' : 'all'}
}

export async function inspectApps(command,args,project,appId,localCore) {
  const {values:v,positionals} = parseArgs({args,options:{...options[command],server:user,'token-file':user},allowPositionals:true})
  const server = v.server ?? process.env.GOVERUN_SERVER ?? localCore
  const remote = server !== undefined
  if (v['token-file'] !== undefined && (!remote || !v['token-file'])) throw new Error('Use --token-file PATH with a company server.')
  const list = command === 'ps'
  if (positionals.length > (list ? 0 : 1)) throw new Error(consoleHelp(command))
  if (remote && v.user !== undefined && !/^(?:[^\s@\p{C}]+@[^\s@\p{C}]+|[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12})$/iu.test(v.user))
    throw new Error('Use a company email or user UUID.')
  if (!remote && v.user !== undefined && !/^[a-z][a-z0-9_]{0,30}$/.test(v.user)) throw new Error('Use a local user name such as dev.')
  if (v.trace === '') throw new Error('Supply a trace UUID.')
  const scope = command === 'audit' && filters(v)
  const name = list ? null : positionals[0] ?? currentApp(remote)
  const app = list ? null : appId(name, remote)
  if (v.tail !== undefined && !/^[1-9]\d{0,4}$/.test(v.tail)) throw new Error('Choose a line count between 1 and 99999.')
  const show = (data,render) => v.json ? console.log(JSON.stringify(data,null,2)) : render(data)
  if (remote) {
    let data = await companyView(server,command,app,v,scope)
    if (localCore && (list || command==='describe')) {
      const {apps}=localProject(project)
      const actual = row => {
        const container=apps.find(a=>a.app===row.app)
        return container ? {...row,...container} : row
      }
      data=list ? data.map(actual) : actual(data)
    }
    if (command === 'logs') return
    const target = v.server === undefined ? '' : ' --server '+new URL(server).origin
    if (list) return show(data.filter(a => v.all || a.status !== 'stopped'),rows => listApps(rows,v.all,target))
    if (command === 'describe') return show(data,d => describe(d,target))
    if (command === 'access') return show(data,d => accessList(d,v.user,target))
    return show(data,events => auditList(app,events,{...v,remote:true}))
  }
  const {apps,query,logs} = localProject(project)
  if (list) return show(apps.filter(a => v.all || a.status !== 'stopped'),rows => listApps(rows,v.all))
  const state = apps.find(a => a.app === app)
  if (!state) throw new Error('No local app named '+app+'. Run goverun ps -a to see available apps.')
  if (command === 'logs') return logs(app,v.tail ?? '80',v.follow)
  if (command === 'describe') {
    if (state.components.postgres !== 'running') return show({...state,metadataAvailable:false},describe)
    return show({...state,metadataAvailable:true,...query(description,{app})},describe)
  }
  if (command === 'access') {
    const data = query(access,{app,who:v.user ?? ''})
    if (v.user && !data.users.length) throw new Error('No local role for '+v.user+'. Run goverun access '+app+'.')
    return show({app,...data},data => accessList(data,v.user))
  }
  show(query(activity,{app,...scope}),events => auditList(app,events,v))
}
