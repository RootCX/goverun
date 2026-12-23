import { styleText } from 'node:util'

export const launcher = process.env.npm_command === 'exec' ? 'npx goverun' : 'goverun'
// Escape terminal control characters even when a value comes from Core.
export const safe = value => String(value ?? '—').replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu,'')
export const paint = (style,value,stream=process.stdout) => stream.isTTY && !('NO_COLOR' in process.env) && process.env.TERM !== 'dumb'
  ? styleText(style,safe(value),{stream}) : safe(value)
const dim = s => paint('dim',s)
const bold = s => paint('bold',s)

export function inputPrompt(label,secret) {
  const marker = paint('cyan','?',process.stderr)
  const field = paint('bold',label,process.stderr)
  const hint = secret ? paint('dim',' [hidden]',process.stderr) : ''
  return marker+' '+field+hint+': '
}

const columns = () => process.stdout.columns || 100
const clock = value => {
  const d = new Date(value)
  if (!value || !Number.isFinite(d.getTime())) return '—'
  const time = d.toTimeString().slice(0,8)
  return d.toDateString() === new Date().toDateString() ? time : d.toLocaleDateString('sv-SE')+' '+time
}

function table(headers, rows, compact) {
  const data = rows.map(row => row.map(safe))
  const widths = headers.map((h,i) => data.reduce((n,r) => Math.max(n,r[i].length),h.length))
  const width = widths.reduce((n,w) => n+w+2,-2)
  const color = s => /^(Running|Enabled|Linked|Created |Updated |Deleted |Enforced|Yes)/.test(s) ? paint('green',s)
    : /^(Denied|Disabled|Degraded|Missing|HTTP [45]|Access revoked|Check policy|Forbidden)/.test(s) ? paint('red',s) : s
  if (width > columns()) {
    if (compact) return compact(data)
    for (const [first,...rest] of data) {
      console.log(bold(first))
      for (const [i,value] of rest.entries()) console.log('  '+dim(headers[i+1].toLowerCase())+'  '+color(value))
    }
    return
  }
  console.log(dim(headers.map((h,i) => i === headers.length-1 ? h : h.padEnd(widths[i])).join('  ')))
  for (const row of data) console.log(row.map((s,i) =>
    color(i === row.length-1 ? s : s.padEnd(widths[i]))).join('  '))
}

const title = value => safe(value.charAt(0).toUpperCase()+value.slice(1))
function hint(...examples) {
  const commands = examples.map(command => command.replace(/^goverun /,launcher+' '))
  const full = commands.join('   ·   ')
  const lines = full.length+6 <= columns() ? [full] : commands
  console.log()
  for (const command of lines) console.log((command.length+6 <= columns() ? dim('Next  ') : '')+safe(command))
}

export function listApps(apps,all,target) {
  const remote = target !== undefined
  if (remote && !apps.length) return console.log(all ? 'No registered apps.' : 'No apps to show. Use goverun ps -a to include stopped apps.')
  if (!apps.length) return console.log(all ? 'No local apps. Run goverun deploy from an app directory.'
    : 'No running apps. Use goverun ps -a to include stopped apps.')
  table(['APP','STATUS','DATABASE','URL'],apps.map(a => [a.app,title(a.status)+(a.replicas ? ' '+a.replicas.ready+'/'+a.replicas.desired : ''),
    a.components.connector ? 'PostgreSQL' : '—',a.url]), rows => {
      for (const [app,status,db,url] of rows) {
        console.log(bold(app)+'  '+status+(db === '—' ? '' : ' · '+db))
        if (url !== '—') console.log(url)
      }
    })
  if (remote && apps.some(a => a.status === 'registered'))
    console.log(dim('Core registration only. Enable console.live in Helm to see replica status.'))
  hint('goverun describe '+apps[0].app+(target ?? ''))
}

export function describe(data,target) {
  const {app,status,components,url,generation,registered,policyEnabled,tables,installedAt,lastRequest,lastWrite,replicas} = data
  const divider = app.length+status.length+(url?.length ?? 0)+4 > columns() ? '\n' : '  '
  console.log(bold(app)+'  '+title(status)+(url ? divider+safe(url) : ''))
  if (!data.metadataAvailable) return console.log('Deployment details unavailable. Run goverun up to start the local database.')
  console.log('Deployment    '+(generation ? '#'+safe(generation)+' · '+clock(installedAt) : 'No active installation'))
  if (replicas) console.log('Replicas      '+safe(replicas.ready)+' of '+safe(replicas.desired)+' ready · '+safe(replicas.updated)+' updated')
  const services = Object.entries(components).map(([name,state]) => safe(name)+' '+safe(state))
  const statuses = services.join(' · ')
  console.log('Services      '+(statuses.length+14 <= columns() ? statuses
    : status === 'running' ? 'All '+services.length+' running' : services.join('\n              ')))
  if (!registered) console.log(paint('yellow','App not registered with Core. Check the last deployment.'))
  if (policyEnabled === false) console.log(paint('red','Data access is disabled. Check the last deployment.'))
  console.log('Last request  '+(lastRequest ? clock(lastRequest) : 'No web requests'))
  console.log('Last write    '+(lastWrite ? clock(lastWrite) : 'No committed changes'))
  if (tables.length) {
    const enforced = tables.filter(t => t.enforced).length
    console.log('\n'+bold('Row security')+'  '+enforced+' of '+tables.length+' tables with forced RLS')
    table(['TABLE','SCOPE','OWNER KEY','ROW SECURITY'],tables.map(t => [t.name,
      ({shared:'Shared',mapped:'Linked customer',user:'Own rows',parent:'Via parent'})[t.scope] ?? 'See policy',
      t.owner,t.enforced ? 'Enforced' : 'Check policy']),rows =>
        table(['TABLE','SCOPE'],rows.map(([name,scope,,rls]) => [name,rls === 'Enforced' ? scope : 'Check policy'])))
  } else console.log(components.connector ? 'No app tables found.' : target !== undefined ? 'No managed tables found.' : 'HTTP only · no managed database')
  hint('goverun access '+app+(target ?? ''),'goverun audit '+app+(target ?? ''))
}

const operations = ['read','create','update','delete']

function grants(user) {
  if (!user.invoke) return 'Cannot open app'
  if (user.wildcard) return 'All app grants'
  const ops = operations.filter(op => user.grants.some(g => g.split('.')[1] === op))
  return ops.length ? ops.map(title).join(', ') : 'Open app'
}

export function accessList({app,users,needsLink,autoProvision,truncated},who,target) {
  const remote = target !== undefined
  console.log(bold(app)+'  '+dim(remote ? 'Company accounts' : 'Local test accounts'))
  if (truncated) console.log('Showing the first 1000 accounts. Use --user with an email or UUID.')
  if (remote && !users.length) return console.log('No matching app grants or customer links.')
  if (!users.length) return console.log('No local roles for this app.')
  const header = ['USER',remote ? 'OPEN APP' : 'ACCESS','DATA GRANTS']
  if (needsLink) header.push(autoProvision ? 'PROFILE' : 'CUSTOMER')
  table(header,users.map(u => {
    const row = [u.user,u.pending ? 'Pending' : u.invoke ? 'Enabled' : 'Disabled',grants(u)]
    if (needsLink) row.push(u.linked ? 'Linked' : u.held ? 'Suspended' : autoProvision ? 'Pending' : 'Missing')
    return row
  }))
  if (needsLink && users.some(u => u.invoke && !u.linked && !u.held))
    console.log(autoProvision ? '\nGoverun creates private profiles on first authorized use.' : '\nA customer link is required for customer rows.')
  if (!who) {
    const example = remote && !/^[a-zA-Z0-9._+@-]+$/.test(users[0].user) ? 'EMAIL' : users[0].user
    return hint('goverun access '+app+' --user '+example+(target ?? ''))
  }
  const [user] = users
  if (!user.invoke || user.wildcard) return
  const rules = new Map()
  for (const grant of user.grants) {
    const [entity,op,scope] = grant.split('.')
    if (!operations.includes(op)) continue
    const key = entity+' '+(scope === 'own' ? 'Own rows' : 'All rows')
    if (!rules.has(key)) rules.set(key,[])
    rules.get(key).push(op)
  }
  if (rules.size) {
    console.log()
    table(['TABLE','SCOPE',...operations.map(a => a.toUpperCase())],[...rules].map(([key,ops]) =>
      [key.split(' ')[0],key.slice(key.indexOf(' ')+1),...operations.map(a => ops.includes(a) ? 'Yes' : '—')]),rows => {
        for (const [name,scope,...grants] of rows) {
          console.log(bold(name)+'  '+dim(scope))
          console.log('  '+operations.filter((_,i) => grants[i] === 'Yes').map(title).join(', '))
        }
      })
  }
  if (/^[a-zA-Z0-9._+@-]+$/.test(who)) hint('goverun audit '+app+' --user '+who+(target ?? ''))
}

function actor(event,app,remote) {
  const {email,actor} = event
  if (remote && email) return email
  if (email === 'operator@example.invalid') return 'Local operator'
  if (email?.endsWith('@'+app+'.test')) return email.split('@')[0]
  if (email) return email
  if (typeof actor === 'string') return actor.slice(0,8)+'…'
  return ['request','response','decision'].includes(event.kind) ? 'Anonymous' : '—'
}

function summary({kind,action='',allowed,details:d={},permission},requests) {
  if (kind === 'write') {
    const verb = ({INSERT:'Created',UPDATE:'Updated',DELETE:'Deleted'})[action] ?? 'Changed'
    const id = String(d.record_id ?? '')
    return verb+' '+(d.table ?? 'record')+(id ? ' #'+(id.length > 20 ? id.slice(0,8)+'…' : id) : '')
  }
  if (kind === 'decision') {
    const target = String(permission).endsWith(':invoke') ? 'Open app' : permission || 'Request'
    return (allowed === false ? 'Denied by Goverun' : allowed ? 'Allowed' : 'Checked')+' · '+target
  }
  if (kind === 'response') {
    if (!requests) {
      if (d.status === 403) return 'Forbidden response · HTTP 403'
      if (d.status === 401) return 'Sign-in required · HTTP 401'
      if (d.status >= 200 && d.status < 400 && (!d.outcome || d.outcome === 'complete'))
        return 'Request completed'
    }
    return 'HTTP '+(d.status ?? '—')+' · '+(d.verb ?? 'Response')+
      (d.outcome && d.outcome !== 'complete' ? ' · '+d.outcome : '')
  }
  if (kind === 'account' && action === 'access')
    return (d.operation === 'none' ? 'Access revoked' : 'Access set to '+d.operation)+' · '+d.user
  if (kind === 'binding') return 'Database identity verified'
  if (kind === 'identity' && typeof action === 'string' && action.startsWith('orm_identities.'))
    return (action.endsWith('DELETE') ? 'Customer unlinked' : 'Customer linked')+(d.user ? ' · '+d.user : '')
  if (kind === 'rbac' && d.user && typeof d.access === 'boolean')
    return (d.access ? (d.previousAccess ? 'Permissions updated' : 'Access granted') : 'Access revoked')+' · '+d.user
  if (action === 'orm_revisions.INSERT') return 'Data policy applied'
  if (action === 'app_installations.INSERT') return 'App installed'
  return title(String(kind || 'event').replaceAll('_',' '))+(d.verb ? ' · '+d.verb : '')
}

export function auditList(app,events,options={}) {
  console.log(bold(app)+'  '+dim(options.changes ? 'Committed changes' : options.denied ? 'Denials and HTTP 401/403' : options.requests ? 'HTTP responses' : 'Activity'))
  if (!events.length) return console.log('No matching events.')
  table(['LOCAL TIME','WHO','WHAT HAPPENED'],events.map(e => [clock(e.at),actor(e,app,options.remote),summary(e,options.requests)]),
    rows => {
      for (const [time,who,message] of rows) {
        console.log(dim(time)+'  '+bold(who))
        console.log('  '+message)
      }
    })
  if (!options.requests && events.some(e => e.kind === 'response' && [401,403].includes(e.details?.status)))
    console.log(dim('\nOnly “Denied by Goverun” confirms a Core denial.'))
  if (!options.remote && !options.changes && !options.trace && !options.denied && !options.requests)
    hint('goverun audit '+app+' --changes','goverun audit '+app+' --denied')
}
