import { test } from 'node:test'
import { strict as assert } from 'node:assert'
import { execFile, execFileSync, spawnSync } from 'node:child_process'
import { promisify } from 'node:util'
import { fileURLToPath } from 'node:url'
import { chmodSync, copyFileSync, existsSync, mkdirSync, readdirSync, statSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createServer } from 'node:http'
import { createHash } from 'node:crypto'
import { remote } from '../../cli/remote.mjs'
import { appId, directoryId } from '../../cli/local.mjs'

import { apiDestinations, buildProfile, certificates, mirrors, targetPort } from '../../cli/build-setup.mjs'

test('guided Git builds use isolated runtimes and require independent approval', () => {
  for (const openshift of [false,true]) {
    const {isolation,builds}=buildProfile(openshift,'registry.company.test:5000/finance')
    assert.deepEqual(isolation,{profile:'hardened',runtimeClassName:openshift?'kata':'gvisor'})
    assert.equal(builds.enabled,true)
    assert.equal(builds.requireSourceApproval,true)
    assert.equal(builds.allowExternalImages,false)
    assert.notEqual(builds.pushSecret,builds.pullSecret)
    assert.equal(!!builds.openShiftSandbox,openshift)
    assert.equal(!!builds.kataFileCapabilities,openshift)
  }
  for (const invalid of ['registry.test','https://registry.test/t','user:pass@registry.test/t','registry.test:65536/t','10.96.0.2/t'])
    assert.throws(()=>buildProfile(false,invalid),/private registry/)
  assert.throws(()=>certificates('-----BEGIN PRIVATE KEY-----'),/public CA/)
})

test('builder routes resolve named ports and keep controller addresses out of the build network', () => {
  const service={metadata:{namespace:'default',name:'kubernetes'},spec:{clusterIP:'10.96.0.1',
    ports:[{name:'https',protocol:'TCP',port:443,targetPort:'secure'}]}}
  const item=port=>({ports:[{port,name:'https',protocol:'TCP'}],endpoints:[{addresses:['192.0.2.1']}]})
  const slices={items:[item(6443)]}
  const targets=apiDestinations(service,slices)
  assert.deepEqual(targets,[{ip:'10.96.0.1',port:443},{ip:'192.0.2.1',port:6443}])
  assert.equal(targetPort(service,443,()=>slices),6443)
  assert.throws(()=>targetPort(service,443,()=>({items:[item(8443),item(6443)]})),/one HTTPS/)
  assert.throws(()=>apiDestinations(service,{items:[]}),/API addresses/)
  const blocked=new Set(['registry.test',...targets.map(t=>t.ip)])
  assert.deepEqual(mirrors('',blocked),[])
  assert.deepEqual(mirrors('mirror.test=192.0.2.5',blocked),[{host:'mirror.test',ip:'192.0.2.5'}])
  for (const invalid of ['registry.test=192.0.2.5','mirror.test=10.96.0.1','mirror.test=192.0.2.1',
      'mirror.test=0.0.0.0/0','mirror.test=127.0.0.1','mirror.test=169.254.169.254','mirror.test=192.0.2.3,mirror.test=192.0.2.4'])
    assert.throws(()=>mirrors(invalid,blocked))
})

test('only inferred directory IDs are normalized', () => {
  assert.equal(directoryId('/tmp/Job-Tracker'),'job_tracker')
  assert.equal(directoryId('/tmp/valid_id'),'valid_id')
  for (const name of ['9-app','core','PG_Demo','東京', 'x'.repeat(32)]) {
    const id = directoryId('/tmp/'+name)
    assert.equal(appId(id),id)
    assert.equal(directoryId('/elsewhere/'+name),id)
    assert.throws(()=>appId(name))
  }
  assert.notEqual(directoryId('App 1'),directoryId('App.1'))
  assert.throws(()=>appId('Job-Tracker'))
})

const cli = fileURLToPath(new URL('../../cli/bin.mjs', import.meta.url))
const image = 'sha256:' + 'a'.repeat(64)

test('the guide stays local and skips prompts in scripts', t => {
  const cwd = mkdtempSync(join(tmpdir(),'goverun-guide-'))
  t.after(() => rmSync(cwd,{recursive:true,force:true}))
  const run = (args,extra={}) => spawnSync(process.execPath,[cli,...args],{
    cwd,env:{GOVERUN_HOME:join(cwd,'home'),npm_command:'exec',...extra},encoding:'utf8',timeout:5000
  })
  const help=run([])
  assert.equal(help.status,0)
  assert.match(help.stdout,/goverun up/)
  assert.doesNotMatch(help.stdout,/What would you like/)
  const guide=run(['guide'])
  assert.equal(guide.status,0)
  assert.match(guide.stdout,/npx goverun example expenses/)
  assert.doesNotMatch(guide.stdout,/What would you like/)
  for (const args of [['guide'],['example','expenses']]) {
    for (const env of [{GOVERUN_SERVER:'https://example.org'},{GOVERUN_TOKEN:'unavailable'}])
      assert.match(run(args,env).stderr,/local administrator/)
    assert.match(run([...args,'--server','https://example.org']).stderr,/local administrator/)
  }
  for (const args of [['guide','expenses'],['example'],['example','../expenses'],['example','expenses','--app','other']])
    assert.equal(run(args).status,1)
  assert.deepEqual(readdirSync(cwd),[])
  mkdirSync(join(cwd,'expenses'))
  writeFileSync(join(cwd,'expenses','app.py'),'original')
  assert.match(run(['example','expenses']).stderr,/already exists/)
  assert.match(run(['init','expenses']).stderr,/Next.js task list/)
  assert.equal(readFileSync(join(cwd,'expenses','app.py'),'utf8'),'original')
  assert.deepEqual(readdirSync(join(cwd,'expenses')),['app.py'])
})

test('CLI validates names and remote targets before invoking Docker', () => {
  assert.match(execFileSync(process.execPath,[cli,'--help'],{ encoding:'utf8' }), /goverun init[\s\S]*deploy/)
  for (const args of [['demo','--server','https://example.org'],['demo','reset','tasks'],['login','postgres'],['create','../app','--app','pg_reserved'],['deploy','--image',image]]) {
    assert.equal(spawnSync(process.execPath,[cli,...args]).status, 1)
  }
})

test('remote requests stay on the selected Core and only contain a digest and idempotency key', async t => {
  process.env.GOVERUN_TOKEN = 'fixture'
  const server = createServer()
  await new Promise(resolve => server.listen(0,'127.0.0.1', resolve))
  t.after(() => server.close())
  const options = { image, server:'http://127.0.0.1:' + server.address().port }
  await assert.rejects(remote('deploy','portal',{ ...options,server:'http://example.org' },[]),/HTTPS/)
  await assert.rejects(remote('deploy','portal',{ ...options,image:'app:latest' },[]),/digest/)
  server.once('request',(req,res) => {
    res.writeHead(307,{ location:'/other' }).end()
  })
  await assert.rejects(remote('deploy','portal',options,[]))
  server.once('request', async (req,res) => {
    assert.equal(req.url,'/api/v1/apps/portal/deployments')
    assert.equal(req.headers.authorization,'Bearer fixture')
    let body=''
    for await (const chunk of req) body+=chunk
    assert.deepEqual(JSON.parse(body),{digest:image,requestId:'fixture'})
    res.writeHead(202).end(JSON.stringify({id:'job',state:'pending'}))
  })
  await remote('deploy','portal',{ ...options,'request-id':'fixture' },[])
})

async function company(t) {
  const calls = []
  let respond
  const server = createServer(async (req,res) => {
    let body = ''
    for await (const chunk of req) body += chunk
    calls.push([req.method,req.url,req.headers.authorization,body])
    respond(res)
  })
  await new Promise(resolve => server.listen(0,'127.0.0.1',resolve))
  t.after(() => server.close())
  const origin = 'http://127.0.0.1:' + server.address().port
  const home = fixture(t).dir
  mkdirSync(join(home,'sessions'))
  writeFileSync(join(home,'sessions',createHash('sha256').update(origin).digest('hex')), 'private-token',{mode:0o600})
  const run = (args,reply,withEnv=false) => {
    respond = typeof reply === 'function' ? reply : res => res.end(JSON.stringify(reply))
    const env = {GOVERUN_HOME:home}
    if (withEnv) env.GOVERUN_SERVER = origin
    return promisify(execFile)(process.execPath,[cli,...args,...(withEnv ? [] : ['--server',origin])],{env})
  }
  return {calls,run}
}

test('company app login uses the existing Core session and prints only one validated web link', async t => {
  const {calls,run} = await company(t)
  const login = ['login','sales-app']
  const code = 'a'.repeat(43)
  const path = '/.goverun/login#' + code
  const hosts = ['https://sales-app.apps.example.org','http://sales-app.localhost:9101','http://sales-app.localhost:52345']
  for (const host of hosts) {
    const result = await run(login,{url:host + path,token:'private-token'})
    assert.equal(result.stdout.trim(),host + path)
    assert.match(result.stderr,/90 seconds/)
    assert.doesNotMatch(result.stderr,/private-token|#a{43}/)
  }
  assert.deepEqual(calls,Array(hosts.length).fill(['POST','/api/v1/apps/sales_app/web-session','Bearer private-token','{}']))
  for (const extra of [['other-user'],['--provider','test'],['--app','other'],['--after','1']])
    await assert.rejects(run([...login,...extra]))
  assert.equal(calls.length,hosts.length)
  for (const url of ['http://sales-app.example.org'+path,'https://other.example.org'+path,
    'https://private-token@sales-app.example.org'+path,'https://sales-app.example.org/path#private-token']) {
    await assert.rejects(run(login,{url}), error => !error.stdout && /Invalid app/.test(error.stderr)
      && !error.stderr.includes(code) && !error.stderr.includes('private-token'))
  }
  await assert.rejects(run(login,res => res.end('private-token')), /Invalid response from Core/)
  await assert.rejects(run(login,res => res.writeHead(401).end('{"error":"private-token"}')),
    error => !error.stdout && /goverun login --server/.test(error.stderr) && !error.stderr.includes('private-token'))
  await assert.rejects(run(login,res => res.writeHead(307,{location:'/other'}).end()))
  assert.ok(calls.every(([,url]) => url.endsWith('/web-session')))
  const token = join(fixture(t).dir,'token')
  writeFileSync(token,'fixture')
  t.mock.method(globalThis,'fetch',async () => Response.json({url:hosts[2] + path}))
  await assert.rejects(remote('login','sales_app',{server:'https://core.example.org','token-file':token},[]),/Invalid app/)
})

test('company audit scopes and pages evidence without printing raw records or credentials', async t => {
  const {calls,run} = await company(t)
  const audit = ['audit','--app','sales-app']
  const trace = '00112233-4455-6677-8899-aabbccddeeff'
  const after = '9007199254740993'
  const event = {app_id:'sales_app',kind:'decision',action:'record.denied',allowed:false,
    parent_trace:trace,authority:{roles:['private-role']},token:'private-token',
    details:{status:403,record_id:'42',body:'private-record',before:{value:'private-record'}}}
  const events = Array.from({length:101},(_,index) => ({...event,id:index+1}))
  const first = await run(audit,res => res.end(JSON.stringify(events).replace('"id":100','"id":'+after)))
  assert.doesNotMatch(first.stdout + first.stderr,/private-/)
  assert.match(first.stderr,new RegExp('--after ' + after))
  const rows = JSON.parse(first.stdout)
  assert.equal(rows.length,100)
  assert.equal(rows.at(-1).id,after)
  assert.equal(rows[0].allowed,false)
  assert.deepEqual(rows[0].details,{status:403,record_id:'42'})
  const scoped = [...audit,'--trace',trace,'--after',after]
  const next = await run(scoped,[{...event,id:'9007199254740994'}])
  assert.equal(next.stderr,'')
  assert.equal(JSON.parse(next.stdout)[0].parent_trace,trace)
  const path = '/api/v1/audit/evidence?app_id=sales_app&limit=101'
  assert.deepEqual(calls,[path,path+'&trace='+trace+'&after='+after].map(url => ['GET',url,'Bearer private-token','']))
  for (const args of [['audit'],[...audit,'--trace','bad'],[...audit,'--after','-1'],[...audit,'--wait']])
    await assert.rejects(run(args))
  assert.equal(calls.length,2)
  for (const row of [{...event,id:1,app_id:'other'},{...event,id:2,parent_trace:null}])
    await assert.rejects(run(scoped,[row]),/Invalid audit response/)
  await assert.rejects(run(audit,res => res.writeHead(403).end('{"error":"private-token"}')),
    error => !error.stdout && /HTTP 403.*admin:audit.read/.test(error.stderr) && !error.stderr.includes('private-token'))
})

const column = (name, type, required = true) => ({ name, type, required, default: null })
const columns = [column('employee_id','uuid'), column('id','uuid'), column('title','text')]

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'goverun-inspect-'))
  t.after(() => rmSync(root, {recursive:true, force:true}))
  const dir = join(root,'app')
  mkdirSync(dir)
  // Keep the test launcher outside the app and away from any developer profile.
  const source = fileURLToPath(new URL('../..',import.meta.url))
  const fixtureCLI = join(root,'cli','bin.mjs')
  mkdirSync(join(root,'cli','vendor'),{recursive:true})
  copyFileSync(join(source,'cli/vendor/uqr.mjs'),join(root,'cli/vendor/uqr.mjs'))
  for (const name of readdirSync(join(source,'cli'))) {
    if (name.endsWith('.mjs') || name==='package.json') copyFileSync(join(source,'cli',name),join(root,'cli',name))
  }
  const file = join(dir,'governance.json')
  const env = {
    GOVERUN_TEST_FIXTURES:'1', COMPOSE_PROJECT_NAME:'gvrtest',
    PATH: dir + ':' + process.env.PATH,
    HOME: dir,
    GOVERUN_DEV_DATABASE_URL: 'postgresql://dev:secret%3Dtest@127.0.0.1:5533/app?sslmode=require',
    GOVERUN_TOKEN: 'never-forward'
  }
  // Unit fixtures replace the driver at its module boundary. tests/orm runs the
  // packed client against PostgreSQL without a host database client.
  const driver = join(root,'cli/node_modules/pg')
  mkdirSync(driver,{recursive:true})
  writeFileSync(join(driver,'index.js'),`const assert = require('node:assert/strict')
module.exports.Client = class {
  constructor(config) {
    this.config = config
    assert.equal(config.user,'dev')
    assert.equal(config.database,'app')
    assert.equal(config.host,'127.0.0.1')
    assert.equal(config.port,5533)
    assert.equal(config.ssl.rejectUnauthorized,true)
    assert.equal(config.enableChannelBinding,true)
    assert.ok(!process.argv.join().includes('secret'))
    assert.ok(!process.env.PGPASSWORD && !process.env.PGOPTIONS && !process.env.GOVERUN_TOKEN && !process.env.GOVERUN_DEV_DATABASE_URL)
  }
  on() {}
  async connect() { assert.equal(await this.config.password(),'secret=test') }
  async query(sql) {
    if (!this.began) {
      assert.match(sql,/BEGIN READ ONLY;.*SET LOCAL search_path = pg_catalog;.*statement_timeout/s)
      this.began=true
    } else if (sql!=='COMMIT') {
      assert.deepEqual(sql.values,['dev'])
      assert.ok(sql.text.includes('n.nspname=$1') && !sql.text.includes('secret'))
      return {rows:[[JSON.parse(require('node:fs').readFileSync('catalog.json','utf8'))]]}
    }
  }
  async end() {}
}`)
  const run = (...args) => spawnSync(process.execPath,[fixtureCLI, ...args],{cwd:dir,env,encoding:'utf8'})
  const catalog = tables => writeFileSync(join(dir,'catalog.json'), JSON.stringify(tables))
  const policy = obj => writeFileSync(file, JSON.stringify(obj))
  const inspect = () => run('inspect','--app','claims','--schema','dev')
  const read = () => JSON.parse(readFileSync(file,'utf8'))
  writeFileSync(join(dir,'Dockerfile'),'FROM scratch\n')
  return {dir,run,catalog,inspect,read,policy,fixtureCLI}
}

test('inspection reads catalog facts locally and never overwrites an existing policy', t => {
  const f = fixture(t)
  f.catalog({expenses:{columns}, alembic_version:{columns}, view:{columns,unsupported:true},
    unsupported:{columns:[...columns, column('computed','unknown')]}})
  const r = f.inspect()
  assert.equal(r.status,0,r.stderr)
  assert(!/secret|never-forward/.test(r.stdout+r.stderr))
  const expected = {version:2,appId:'claims',schema:'dev',tables:{
    expenses:{scope:'user',owner:'employee_id',select:[],insert:[],update:[],delete:false}
  }}
  assert.deepEqual(f.read(),expected)
  expected.tables.expenses.select = ['title']
  f.policy(expected)
  assert.match(f.inspect().stdout,/without changing it/)
  assert.deepEqual(f.read(),expected)
  writeFileSync(join(f.dir,'manifest.json'),'{}')
  assert.match(f.run('deploy').stderr,/either manifest.json or governance.json/)
})

test('direct inspections reject ambiguous or unenforceable settings without exposing credentials', t => {
  const f = fixture(t)
  const inspect = source => spawnSync(process.execPath,[f.fixtureCLI,'inspect','--app','claims','--schema','dev'],{
    cwd:f.dir,encoding:'utf8',env:{HOME:f.dir,PATH:f.dir,PGOPTIONS:'untrusted',PGPASSWORD:'untrusted',
      GOVERUN_DEV_DATABASE_URL:'postgresql://dev:secret%3Dtest@'+source}
  })
  for (const [source,reason] of [
    ['db.example.org/app?sslmode=disable',/verified TLS/],
    ['127.0.0.1/app?channel_binding=require',/channel_binding=require/],
    ['127.0.0.1/app?sslmode=require&sslmode=disable',/Invalid PostgreSQL/],
    ['127.0.0.1/app?sslmode=no-verify',/Invalid PostgreSQL/],
    ['127.0.0.1/app?options=untrusted',/Invalid PostgreSQL/],
    ['127.0.0.1/app?sslcert=missing',/Invalid PostgreSQL/]
  ]) {
    const r = inspect(source)
    assert.equal(r.status,1)
    assert.match(r.stderr,reason)
    assert.doesNotMatch(r.stdout+r.stderr,/secret|postgresql:|untrusted/)
  }
  assert.ok(!existsSync(join(f.dir,'governance.json')))
  f.catalog({expenses:{columns}})
  const valid = inspect('127.0.0.1:5533/app?sslmode=verify-full')
  assert.equal(valid.status,0,valid.stderr)
})

test('incompatible metadata and ambiguous writes fail before starting local services', t => {
  const f = fixture(t)
  f.catalog({expenses:{columns}})
  assert.equal(f.inspect().status,0)
  const policy = f.read()
  for (const [invalid, error] of [
    [{owner:'id'}, /owner/], [{columns}, /governance.json/], [{delete:'false'}, /governance.json/],
    [{select:['missing']}, /existing column/], [{select:['title'],update:['employee_id']}, /immutable/],
    [{insert:['employee_id']}, /required/], [{update:['title']}, /readable/]
  ]) {
    f.policy({...policy,tables:{expenses:{...policy.tables.expenses,...invalid}}})
    const r = f.run('deploy')
    assert.equal(r.status,1)
    assert.match(r.stderr,error)
  }
  f.policy(policy)
  f.catalog({expenses:{columns,unsupported:true}})
  assert.match(f.run('deploy').stderr,/requires review/)
  f.catalog({})
  assert.match(f.run('deploy').stderr,/Missing governed table/)
})

test('unsafe uniqueness and ungoverned parents fail before deployment', t => {
  const f = fixture(t)
  f.policy({appId:'claims',schema:'dev',tables:{expenses:{owner:'employee_id'}}})
  f.catalog({expenses:{columns,indexes:[{unique:true,columns:['title']}]}})
  assert.match(f.run('deploy').stderr,/unique keys must include the row owner/)
  f.catalog({expenses:{columns,references:[{column:'title',table:'other'}]}})
  assert.match(f.run('deploy').stderr,/parent table must also be governed/)
})

test('legacy policies stay v1 until every v2 scope is explicit', t => {
  const f = fixture(t)
  f.catalog({expenses:{columns}})
  const v1 = {appId:'claims',schema:'dev',tables:{expenses:{owner:'employee_id',select:['title']}}}
  f.policy(v1)
  assert.equal(f.inspect().status,0)
  assert.deepEqual(f.read(),v1)
  f.policy({...v1,version:2})
  assert.match(f.inspect().stderr,/choose scope/)
  f.policy({...v1,tables:{expenses:{...v1.tables.expenses,scope:'user'}}})
  assert.match(f.inspect().stderr,/version to 2/)
})

test('inspection accepts only closed text lists and keeps private imports out of runtime grants', async () => {
  const {snapshot} = await import('../../cli/schema.mjs')
  const {validateSamples} = await import('../../cli/samples.mjs')
  const field = (name,type,def=null) => ({name,type,required:true,default:def})
  const id = field('id','bigint','identity')
  const created = field('created_at','timestamp(6) without time zone')
  const updated = field('updated_at','timestamp(6) with time zone')
  const statuses = ['NEW','PENDING','IN REVIEW','CLOSED','EXPIRED']
  const values = labels => labels.map(v => "'"+v+"'::character varying").join(', ')
  const expr = labels => '((status)::text = ANY ((ARRAY['+values(labels)+'])::text[]))'
  const check = {column:'status',identifier:'status',expression:expr(statuses)}
  const people = {scope:'mapped',owner:'id',select:['name'],importOnly:['private_value','created_at']}
  const requests = {scope:'mapped',owner:'user_id',select:['status','created_at','updated_at'],
    insert:['user_id','status','created_at','updated_at'],update:['status','updated_at']}
  const catalog = {
    people:{columns:[created,id,field('name','text'),field('private_value','text')]},
    requests:{columns:[created,id,field('status','character varying(20)'),updated,field('user_id','bigint')],checks:[check]}
  }
  const read = (tables={},checks=[check]) => snapshot({version:2,tables:{people,requests,...tables}},
    {inspect:()=>structuredClone({...catalog,requests:{...catalog.requests,checks}})},false)
  const contract = read()
  assert.deepEqual(contract.tables.requests.columns[2].allowedValues,statuses)
  assert.doesNotMatch(JSON.stringify(contract), /ANY|checks|expression/)
  const row = {id:42,name:'Example',private_value:'!disabled',created_at:'2001-01-01T00:00:00'}
  validateSamples({people:[row]},contract)
  for (const bad of [{...row,private_value:null},{...row,other:'value'}])
    assert.throws(()=>validateSamples({people:[bad]},contract),/required fields/)
  for (const expression of [check.expression+' OR true', '(status IS NOT NULL)', expr([]),
    expr(['NEW','NEW']),expr(['A'.repeat(64)]),expr(Array.from({length:129},(_,i)=>String(i)))])
    assert.throws(()=>read({},[{...check,expression}]),/requires review/)
  assert.throws(()=>read({},[check,check]),/requires review/)
  for (const grant of [{select:['private_value']},{importOnly:['id']},{importOnly:['unknown']},
    {importOnly:['private_value','private_value']},{insert:['private_value']},{update:['private_value']}])
    assert.throws(()=>read({people:{...people,...grant}}),/importOnly|read-only/)
  assert.throws(()=>read({requests:{...requests,importOnly:['status']}}),/importOnly/)
  assert.throws(()=>read({requests:{...requests,update:['created_at']}}),/immutable/)
  assert.throws(()=>read({requests:{...requests,insert:['user_id','status']}}),/Missing created_at/)
})

test('automatic profiles require one immutable identity and compatible sources for every required field', async () => {
  const {snapshot} = await import('../../cli/schema.mjs')
  const {validateSamples} = await import('../../cli/samples.mjs')
  const id = {...column('id','bigint'),default:'identity'}
  const people = {scope:'mapped',owner:'id',select:['Email','name','active'],importOnly:['hash','created_at'],
    provision:{Email:'email',name:'displayName',active:'false',hash:'disabled',created_at:'now'}}
  const orders = {scope:'mapped',owner:'buyer'}
  const source = {columns:[id,column('Email','character varying(100)'),column('name','text'),
    column('active','boolean'),column('hash','character varying'),column('created_at','timestamp(3) without time zone')]}
  const owner = {columns:[id,column('buyer','bigint')],references:[{column:'buyer',table:'people'}]}
  const read = (profile={}, related=owner, fields=source) => snapshot({version:2,tables:{people:{...people,...profile},orders}},
    {inspect:()=>structuredClone({people:fields,orders:related})},false)
  const contract = read()
  assert.deepEqual(contract.tables.people.provision,people.provision)
  for (const field of ['hash','active','name'])
    assert.throws(()=>read({},owner,{...source,indexes:[{unique:true,columns:[field]}]}),/unique profile/)
  assert.doesNotThrow(()=>read({},owner,{...source,indexes:[{unique:true,columns:['Email']}]}))
  assert.throws(()=>validateSamples({people:[{id:1}]},contract),/Automatic profiles/)
  for (const provision of [null, [], true, {}, {Email:'email'},
    ...[{id:'email'}, {Email:'custom'}, {Email:'disabled'}, {name:'now'}, {active:false}, {other:'email'},
        {active:'true'}, {hash:'disabled()'}, {created_at:'email'}].map(overrides=>({...people.provision,...overrides}))])
    assert.throws(()=>read({provision}),/provision|use email/)
  for (const change of [{protectedRead:true},{select:['Email','active']},{delete:true}])
    assert.throws(()=>read(change),/provision|read-only/)
  assert.throws(()=>read({}, {...owner,references:[]}),/must reference/)
  assert.throws(()=>read({}, owner, {...source,references:[{column:'Email',table:'orders'}]}),/foreign keys/)
  for (const tweak of [{allowedValues:['one']}, {type:'boolean',default:'false'}])
    assert.throws(()=>read({},owner,{columns:source.columns.map(c=>c.name==='name'?{...c,...tweak}:c)}),/provision/)
  const auto = {scope:'mapped',owner:'id',provision:{}}
  const inspect = tables => snapshot({version:2,tables},{inspect:()=>({a:{columns:[id]},b:{columns:[id]}})},false)
  assert.deepEqual(inspect({a:auto,b:{scope:'shared'}}).tables.a.provision,{})
  assert.throws(()=>inspect({a:auto,b:auto}),/only one/)
  assert.throws(()=>inspect({a:auto,b:{scope:'mapped',owner:'id'}}),/must reference/)
  assert.throws(()=>inspect({a:{...auto,scope:'user'}}),/owner/)
})

test('shop schemas keep explicit private ownership and read-only catalogs', t => {
  const f = fixture(t)
  const id = {...column('id','integer'),default:'identity'}
  const status = {...column('status','enum'),enumName:'orderstatus',enumValues:['PLACED','DELIVERED']}
  const schema = {
    products:{columns:[id,column('name','text')]},
    users:{columns:[column('Email','text'),id],indexes:[{unique:true,columns:['Email']}]},
    orders:{columns:[column('customer_id','integer'),id,status],references:[{column:'customer_id',table:'users'}]},
    items:{columns:[id,column('order_id','integer'),column('product_id','integer')],
      references:[{column:'order_id',table:'orders'},{column:'product_id',table:'products'}]}
  }
  f.catalog(schema)
  assert.equal(f.inspect().status,0)
  const policy = f.read()
  assert.deepEqual(Object.keys(policy.tables),Object.keys(schema))
  for (const table of Object.values(policy.tables)) assert.equal(table.scope,'')
  assert.match(f.run('deploy').stderr,/choose scope/)
  const tables = {
    products:{scope:'shared', select:['name']},
    users:{scope:'mapped',owner:'id',select:['Email']},
    orders:{scope:'mapped',owner:'customer_id',select:['status'],insert:['customer_id','status']},
    items:{scope:'parent',owner:'order_id',select:['product_id'],insert:['order_id','product_id']}
  }
  f.policy({...policy,tables})
  const result = f.inspect()
  assert.equal(result.status,0,result.stderr)
  for(const [table,patch,error] of [
    ['products',{owner:''},/omit owner/],['products',{update:['name']},/read-only/],
    ['users',{delete:true},/read-only/],['users',{protectedRead:true},/incompatible protectedRead/],
    ['orders',{scope:'user'},/UUID/],['orders',{update:['customer_id']},/immutable/],
    ['orders',{protectedRead:true},/read-only/],['orders',{protectedRead:'true'},/boolean/],
    ['orders',{customerId:42},/governance.json/], ['items',{owner:'product_id',insert:[]},/incompatible foreign key/],
  ]) {
    f.policy({...policy,tables:{...tables,[table]:{...tables[table],...patch}}})
    assert.match(f.inspect().stderr,error,JSON.stringify(patch))
  }
  f.policy({...policy,tables})
  for(const bad of [{enumName:'not.sql'}, {enumValues:[]}, {enumValues:['DUP','DUP']}, {default:'unknown'}]) {
    f.catalog({...schema,orders:{...schema.orders,columns:[...schema.orders.columns.slice(0,-1),{...status,...bad}]}})
    assert.match(f.inspect().stderr,/requires review.*status/,JSON.stringify(bad))
  }
})

test('local identity links and fixtures stay inside the local operator', t => {
  const f = fixture(t)
  writeFileSync(join(f.dir,'docker'),`#!/usr/bin/env node
if (process.env.GOVERUN_TOKEN || process.env.GOVERUN_DEV_DATABASE_URL) process.exit(1)
if (process.argv[2]==='context') {console.log('unix:///test.sock');process.exit(0)}
console.log(JSON.stringify({args:process.argv.slice(process.argv.indexOf('operator')+1),data:require('node:fs').readFileSync(0,'utf8')}))
`, {mode:0o700})
  const seed = '{"table":"users","rows":[{"id":9223372036854775807}]}'
  writeFileSync(join(f.dir,'users.json'),seed)
  const local = (...args) => {
    const r=f.run(...args)
    assert.equal(r.status,0,r.stderr)
    return JSON.parse(r.stdout)
  }
  assert.deepEqual(local('seed','--app','shop','users.json'),{args:['seed','shop'],data:seed})
  assert.deepEqual(local('login','shop','paul'),{args:['login','shop','paul'],data:''})
  assert.deepEqual(local('audit','shop','--raw'),{args:['audit','shop'],data:''})
  assert.deepEqual(local('link-user','--app','shop','paul','42'),{args:['link-user','shop','paul','42'],data:''})
  for(const value of ['0','+1','01','42.5','9223372036854775808'])
    assert.match(f.run('unlink-user','--app','shop','paul',value).stderr,/positive integer/,value)
  assert.equal(f.run('seed','--app','shop','--server','https://invalid.invalid','users.json').status,1)
})

test('remote links require a specific approved plan and preserve bigint customer IDs', async t => {
  const user = '00112233-4455-6677-8899-aabbccddeeff'
  const customerId = '9223372036854775807'
  const plan = 'a'.repeat(64)
  const calls = []
  const server = createServer(async (req,res)=>{
    let data=''
    for await(const part of req) data+=part
    calls.push({path:req.url,method:req.method,body:JSON.parse(data)})
    res.end('{}')
  })
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve))
  t.after(()=>server.close())
  const token = join(fixture(t).dir,'token')
  writeFileSync(token,'test')
  const options = {server:'http://127.0.0.1:'+server.address().port, plan, 'token-file':token}
  await assert.rejects(remote('link-user','shop',{...options,plan:''},[user,'42']),/plan/)
  await assert.rejects(remote('link-user','shop',options,['paul','42']),/UUID/)
  for(const action of ['link','unlink']) await remote(action+'-user','shop',options,[user,customerId])
  assert.deepEqual(calls,['link','unlink'].map(action=>({
    path:'/api/v1/apps/shop/deployments/identities',method:'POST',body:{user,action,customerId,plan}
  })))
})

test('approved actions send only record and request IDs once to the authenticated Core', async t => {
  const requestId = '00112233-4455-6677-8899-aabbccddeeff'
  const calls = []
  const server = createServer(async (req,res)=>{
    let data=''
    for await(const part of req) data+=part
    calls.push({path:req.url,method:req.method,auth:req.headers.authorization,body:JSON.parse(data)})
    res.setHeader('x-rootcx-trace','aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee')
    if (calls.length > 1) return res.writeHead(503).end('{"error":"unavailable"}')
    res.end('{"id":9223372036854775807}')
  })
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve))
  t.after(()=>server.close())
  const origin='http://127.0.0.1:'+server.address().port
  const token=join(fixture(t).dir,'token')
  writeFileSync(token,'fixture')
  const options={server:origin,record:'42','request-id':requestId,'token-file':token}
  const invoke = (...flags) => promisify(execFile)(process.execPath,[cli,'action','send_order','--app','shop',...flags],
    {env:{GOVERUN_TOKEN:'fixture',GOVERUN_DEV_DATABASE_URL:'forbidden'}})
  await assert.rejects(invoke('--record','42','--request-id',requestId),/--server/)
  await assert.rejects(invoke('--server',origin,'--wait'),/goverun action/)
  for (const record of ['','01','9223372036854775808','-1','abc'])
    await assert.rejects(remote('action','shop',{...options,record},['send_order']),/--record/,record)
  for (const id of ['','not-a-uuid','00000000-0000-0000-0000-000000000000'])
    await assert.rejects(remote('action','shop',{...options,'request-id':id},['send_order']),/--request-id/,id)
  await assert.rejects(remote('action','shop',options,['../admin']),/action name/)
  const run = id => invoke('--server',origin,'--record',id,'--request-id',requestId)
  const first = await run('42')
  assert.equal(first.stdout.trim(),'{"id":9223372036854775807}')
  assert.match(first.stderr,/Core trace aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee/)
  await assert.rejects(run(requestId),e=>/HTTP 503.*audit trail/.test(e.stderr) && /Core trace aaaaaaaa/.test(e.stderr))
  assert.deepEqual(calls,['42',requestId].map(recordId=>({
    path:'/api/v1/apps/shop/actions/send_order',method:'POST',auth:'Bearer fixture',body:{recordId,requestId}
  })))
})

test('links stay private, project-specific, and opt-in for local deployments', t => {
  const f = fixture(t)
  const home = mkdtempSync(join(tmpdir(), 'goverun-home-'))
  t.after(() => rmSync(home, {recursive:true, force:true}))
  const run = (args,extra={},cwd=f.dir) => spawnSync(process.execPath,[f.fixtureCLI,...args],{
    cwd,encoding:'utf8',env:{HOME:home,PATH:f.dir+':'+process.env.PATH,...extra}
  })
  const setup = ['inspect','--app','claims','--schema','dev','--link']
  const params = {GOVERUN_DEV_DATABASE_URL:'postgresql://dev:secret%3Dtest@127.0.0.1:5533/app?sslmode=require'}
  f.catalog({expenses:{columns,indexes:[{unique:false,columns:['employee_id']}]}})
  assert.match(run(setup,{GOVERUN_DEV_DATABASE_URL:'postgresql://dev@prod.invalid/db'}).stderr,/Only link/)
  const linked = run(setup,params)
  assert.equal(linked.status,0,linked.stderr)
  assert.doesNotMatch(linked.stdout + linked.stderr + JSON.stringify(f.read()),/secret|5533/)
  const file=join(home,'.goverun','sources')
  const sources=readdirSync(file)
  assert.equal(sources.length,1)
  const source=join(file,sources[0])
  assert.equal(statSync(source).mode & 0o777,0o600)
  const approved=f.read()
  approved.tables.expenses.select=['title']
  f.policy(approved)
  assert.equal(run(setup,params).status,0)
  assert.deepEqual(f.read(), approved)
  assert.match(run(['deploy','.', '--app','claims','--server','https://invalid.invalid']).stderr,/Set GOVERUN_DEV_DATABASE_URL/)
  assert.match(run(['deploy'],{GOVERUN_DEV_DATABASE_URL:'bogus'}).stderr,/Set GOVERUN_DEV_DATABASE_URL/)
  f.catalog({})
  assert.match(run(['deploy']).stderr,/Missing governed table/)
  const other=join(home,'other')
  mkdirSync(other)
  for(const name of ['Dockerfile','governance.json']) copyFileSync(join(f.dir,name),join(other,name))
  assert.match(run(['deploy'],{},other).stderr,/No saved development link/)
  chmodSync(source,0o644)
  assert.match(run(['deploy']).stderr,/Unsafe development link/)
})

test('only the batch commitment enters a proposal, and a mismatched release receives no rows', async t => {
  const { dir } = fixture(t)
  const file = join(dir,'batch.json')
  const rows = {table:'expenses',rows:[{employee_id:'00112233-4455-6677-8899-aabbccddeeff',title:'private travel'}]}
  writeFileSync(file, JSON.stringify(rows))
  const token = join(dir,'token')
  writeFileSync(token,'test')
  const id = '1c2b9f1e-f700-4893-9aed-7ade872f9539'
  let approval, body
  const uploads = []
  const server = createServer(async (req,res) => {
    let text = ''
    for await (const data of req) text += data
    res.setHeader('content-type','application/json')
    if (req.url.endsWith('/deployments')) {
      body = JSON.parse(text)
      approval = body.contract.adoption
      return res.end(JSON.stringify({id,state:'pending'}))
    }
    if (req.method === 'GET') return res.end(JSON.stringify(approval))
    uploads.push(text)
    res.end('{"imported":1}')
  })
  server.listen(0,'127.0.0.1')
  await new Promise(resolve=>server.once('listening',resolve))
  t.after(()=>server.close())
  const options = {server:'http://127.0.0.1:'+server.address().port, 'token-file':token}
  await remote('deploy','claims',{...options, image, adoption:file,
    contract:{tables:{expenses:{insert:['employee_id','title']}}}},[])
  assert.doesNotMatch(JSON.stringify(body),/private travel|00112233|batch.json/)
  assert.match(approval.sha256,/^[a-f0-9]{64}$/)
  assert.equal(approval.rows,1)
  await remote('import','claims',options,[id,file])
  writeFileSync(file,JSON.stringify(rows)+'\n')
  await assert.rejects(remote('import','claims',options,[id,file]),/does not match/)
  assert.deepEqual(uploads,[JSON.stringify(rows)])

  const mapped = {scope:'mapped',owner:'customer_id',insert:['customer_id','status']}
  const propose = orders => remote('deploy','claims',{...options, image, adoption:file,
    contract:{version:2,tables:{orders}}},[])
  const orders = '{"table":"orders","rows":[{"customer_id":42,"status":"private order"},{"customer_id":9223372036854775807}]}'
  writeFileSync(file,orders)
  const users = {scope:'mapped',owner:'id',provision:{}}
  await assert.rejects(remote('deploy','claims',{...options,image,adoption:file,
    contract:{version:2,tables:{orders:mapped,users}}},[]),/cannot import mapped/)
  await propose(mapped)
  assert.doesNotMatch(JSON.stringify(body),/private order|9223372036854775807/)
  assert.deepEqual(Object.keys(approval).sort(),['rows','sha256','table'])
  assert.equal(approval.rows,2)
  await remote('import','claims',options,[id,file])
  assert.deepEqual(uploads,[JSON.stringify(rows),orders])
  await assert.rejects(propose({...mapped,scope:'parent'}),/Adopt only/)
  await assert.rejects(propose({...mapped,insert:[]}),/Adopt only/)
  for (const owner of ['0','-1','1.5','42.0','4.2e1','"42"','null','9223372036854775808']) {
    writeFileSync(file,orders.replace('9223372036854775807',owner))
    await assert.rejects(propose(mapped),/customer_id.*positive JSON integer/)
  }
  writeFileSync(file,orders.replace('"customer_id":42,',''))
  await assert.rejects(propose(mapped),/customer_id.*positive JSON integer/)
})

test('the source launcher creates an app with Node alone and preserves existing files', t => {
  const {dir} = fixture(t)
  const root = join(dir,'..')
  const launcher = join(root,'goverun')
  copyFileSync(fileURLToPath(new URL('../../goverun',import.meta.url)),launcher)
  mkdirSync(join(root,'next/app'),{recursive:true})
  writeFileSync(join(root,'next/app/page.tsx'),'export default function Page() {}')
  writeFileSync(join(root,'next/manifest.json'),'{"appId":"__APP_ID__"}')
  const create = () => spawnSync(process.execPath,[launcher,'create','tasks'],{cwd:dir,env:{PATH:dir,HOME:dir},encoding:'utf8'})
  const result = create()
  assert.equal(result.status,0,result.stderr)
  assert.equal(readFileSync(join(root,'apps/tasks/app/page.tsx'),'utf8'),'export default function Page() {}')
  const file = join(root,'apps/tasks/manifest.json')
  assert.equal(JSON.parse(readFileSync(file)).appId,'tasks')
  writeFileSync(file,'edited')
  assert.equal(create().status,1)
  assert.equal(readFileSync(file,'utf8'),'edited')
})

test('the quickstart and all three source charts match the CLI release', () => {
  const read = path => readFileSync(new URL('../../' + path, import.meta.url), 'utf8')
  const { version } = JSON.parse(read('cli/package.json'))
  const quickstart = read('README.md')
  for (const doc of [quickstart, read('cli/README.md')]) {
    assert.ok(doc.split('\n').includes('npx goverun'))
    for (const title of ['Try Goverun locally','Connect to your organization','Install Goverun for your team'])
      assert.ok(doc.includes(title))
  }
  const install = version.includes('-dev.') ? './cli' : 'goverun@' + version
  assert.ok(quickstart.includes('npm install -g ' + install + '\ngoverun up'))
  for (const [, pin] of quickstart.matchAll(/\bgoverun@([\w.-]+)/g)) {
    assert.equal(pin, version)
    assert.ok(!pin.includes('-dev.'))
  }
  assert.ok(quickstart.includes('goverun deploy --local "$(npm root -g)/goverun/templates/hello"'))
  const installSkill = 'npx skills add "$(npm root -g)/goverun" -g'
  for (const doc of [quickstart, read('cli/README.md')]) assert.ok(doc.split('\n').includes(installSkill))
  assert.ok(read('examples/hello/Dockerfile').includes('COPY --chmod=0444 server.mjs'))
  assert.ok(read('examples/hello/server.mjs').includes('x-goverun-email'))
  for (const [dir, name] of [['chart', 'goverun'], ['workload', 'goverun-workload'], ['chart/charts/goverun-database', 'goverun-database']]) {
    const lines = read('deploy/onprem/' + dir + '/Chart.yaml').split('\n')
    assert.ok(lines.includes('name: ' + name), dir)
    assert.ok(lines.includes('version: ' + version), dir)
  }
})

test('private npm installs expose only public runtime files to non-root Compose services', async t => {
  const { mounts } = await import('../../cli/mounts.mjs')
  const root = mkdtempSync(join(tmpdir(), 'goverun-mounts-'))
  t.after(() => rmSync(root, {recursive:true,force:true}))
  const home = join(root, 'state')
  const source = fileURLToPath(new URL('../..', import.meta.url))
  const previous = process.umask(0o077)
  try {
    const dir = mounts(source, home)
    assert.equal(mounts(source, home), dir)
    const mode = path => statSync(path).mode & 0o777
    assert.equal(mode(home), 0o700)
    assert.equal(mode(dir), 0o700)
    assert.deepEqual(readdirSync(dir), ['docker'])
    for (const name of ['docker/operator.ts', 'docker/web.ts']) {
      assert.equal(mode(join(dir,name)), 0o444)
      assert.deepEqual(readFileSync(join(dir,name)), readFileSync(join(source,name)))
    }
  } finally {
    process.umask(previous)
  }
})

test('Compose inspection uses one project-bound local service and can recheck an incomplete draft', t => {
  const f = fixture(t)
  const home = mkdtempSync(join(tmpdir(),'goverun-source-'))
  t.after(() => rmSync(home,{recursive:true,force:true}))
  const run = (args,extra={}) => spawnSync(process.execPath,[cli,...args],{
    cwd:f.dir, encoding:'utf8', env:{HOME:home,PATH:f.dir+':'+process.env.PATH,GOVERUN_TOKEN:'secret',...extra}
  })
  const docker = join(f.dir,'docker')
  writeFileSync(docker,`#!/usr/bin/env node
const fs=require('node:fs')
const [verb,...args]=process.argv.slice(2)
if (process.env.GOVERUN_TOKEN || process.env.GOVERUN_DEV_DATABASE_URL) process.exit(1)
if (verb==='context') console.log('unix:///test.sock')
else if (verb==='ps' && args.includes('label=com.docker.compose.service=storage')) {
  if (process.env.DOCKER_HOST!=='unix:///test.sock') process.exit(1)
  process.stdout.write(fs.readFileSync('running'))
} else if (verb==='exec') {
  if (!args.includes('a'.repeat(64)) || args.at(-1)!=='dev' || !fs.readFileSync(0,'utf8').startsWith('\\nBEGIN READ ONLY;')) process.exit(1)
  process.stdout.write(fs.readFileSync('catalog.json'))
} else process.exit(1)
`,{mode:0o700})
  const running = entries => writeFileSync(join(f.dir,'running'),entries.join('\n'))
  const match = 'a'.repeat(64)+'\tlocalshop\t'+f.dir
  const other = 'b'.repeat(64)+'\tother\t'+home
  running([other,match])
  f.catalog({expenses:{columns}})
  const draft = {appId:'claims',schema:'dev',tables:{expenses:{owner:'',select:[]}}}
  f.policy(draft)
  const args = ['inspect','--compose','storage']
  const scan = run([...args,'--catalog'])
  assert.equal(scan.status,0,scan.stderr)
  assert.match(scan.stdout,/employee_id/)
  assert.deepEqual(f.read(),draft)
  assert.equal(readdirSync(home).length,0)
  assert.notEqual(run([...args,'--link']).status,0)
  assert.deepEqual(f.read(),draft)
  f.policy({...draft,version:2,tables:{expenses:{scope:'user',owner:'employee_id',select:['title']}}})
  assert.equal(run([...args,'--link']).status,0)
  assert.equal(run(['inspect']).status,0)
  const links=join(home,'.goverun','sources')
  const link=join(links,readdirSync(links)[0])
  assert.deepEqual(JSON.parse(readFileSync(link)),{service:'storage',project:'localshop'})
  assert.equal(statSync(link).mode & 0o777,0o600)
  running([other,match,match])
  assert.match(run(['deploy']).stderr,/exactly one/)
  running([match.replace('localshop','different')])
  assert.match(run(['deploy']).stderr,/exactly one/)
  running([other])
  assert.match(run(['inspect']).stderr,/exactly one/)
  assert.match(run(args,{DOCKER_HOST:'tcp://remote.invalid'}).stderr,/local Docker socket/)
  for (const flags of [['inspect','--compose','--bad'],['deploy','--compose','storage'],
    ['inspect','--link','--catalog'],['inspect','--compose','storage','--server','https://invalid.invalid']])
    assert.notEqual(run(flags).status,0)
})

test('local samples are opt-in, private and limited to selected read-only rows', t => {
  const f=fixture(t)
  const home=mkdtempSync(join(tmpdir(),'goverun-samples-'))
  t.after(() => rmSync(home,{recursive:true,force:true}))
  const file=join(home,'synthetic.json')
  const run = args => spawnSync(process.execPath,[f.fixtureCLI,...args],{cwd:f.dir, encoding:'utf8',
    env:{HOME:home,PATH:f.dir+':'+process.env.PATH,GOVERUN_DEV_DATABASE_URL:'postgresql://dev:secret%3Dtest@127.0.0.1:5533/app?sslmode=require'}})
  const identity={...column('id','integer'),default:'identity'}
  const customers = {columns:[identity,column('name','text'),column('password','text',false)]}
  f.catalog({customers,expenses:{columns}})
  const policy={version:2,appId:'claims',schema:'dev',tables:{
    customers:{scope:'mapped',owner:'id',select:['name']},
    expenses:{scope:'user',owner:'employee_id',select:['title']}
  }}
  f.policy(policy)
  const data={customers:[{id:1,name:'Synthetic'}]}
  const args=['inspect','--link','--sample',file]
  for (const invalid of [{}, {customers:[{id:1}]}, {customers:[{id:1,name:'x',password:'secret'}]},
    {customers:[{id:1,name:'x'},{id:2,name:'y'}]}, {expenses:[{id:1,title:'x'}]}]) {
    writeFileSync(file,JSON.stringify(invalid))
    assert.notEqual(run(args).status,0)
  }
  writeFileSync(file,JSON.stringify(data))
  assert.notEqual(run(['inspect','--sample',file]).status,0)
  assert.notEqual(run(['deploy','--sample',file]).status,0)
  copyFileSync(file,join(f.dir,'in-app'))
  assert.match(run(['inspect','--link','--sample','in-app']).stderr,/outside/)
  const result=run(args)
  assert.equal(result.status,0,result.stderr)
  assert.doesNotMatch(result.stdout+result.stderr,/Synthetic|secret/)
  assert.deepEqual(f.read(),policy)
  const links=join(home,'.goverun','sources')
  assert.deepEqual(JSON.parse(readFileSync(join(links,readdirSync(links)[0]))).samples,data)
  f.policy({...policy,tables:{...policy.tables, customers:{...policy.tables.customers,protectedRead:true}}})
  assert.match(run(args).stderr,/read-only/)
})

test('local subnet allocation is stable across deploy order and rejects incompatible prefixes', async t => {
  const { localNetworks } = await import('../../cli/mounts.mjs')
  const home = mkdtempSync(join(tmpdir(),'goverun-pool-'))
  const prev = process.env.GOVERUN_SUBNET_PREFIX
  t.after(() => {
    rmSync(home,{recursive:true,force:true})
    if (prev === undefined) delete process.env.GOVERUN_SUBNET_PREFIX
    else process.env.GOVERUN_SUBNET_PREFIX = prev
  })
  const file = join(home,'.goverun','networks.json')
  const read = () => JSON.parse(readFileSync(file, 'utf8')).networks
  delete process.env.GOVERUN_SUBNET_PREFIX
  localNetworks(home,'catalog')
  assert.deepEqual(readdirSync(home),[])
  process.env.GOVERUN_SUBNET_PREFIX = '10.211'
  localNetworks(home)
  localNetworks(home,'my_store')
  const before = read()
  localNetworks(home,'accounting')
  localNetworks(home,'my_store')
  const after = read()
  assert.equal(Object.keys(after).length,4)
  assert.deepEqual(before['net-my-store'], after['net-my-store'])
  assert.equal(new Set(Object.values(after).map(net=>net.ipam.config[0].subnet)).size,4)
  for (const prefix of ['10.212','10.256','127.0','10.01','junk']) {
    process.env.GOVERUN_SUBNET_PREFIX = prefix
    assert.throws(() => localNetworks(home))
    assert.deepEqual(read(),after)
  }
})

test('startup checks use an offline probe and discard the app container after a failure', t => {
  const f = fixture(t)
  const fake = join(f.dir,'docker')
  const lines = join(f.dir,'checks')
  writeFileSync(fake,`#!/usr/bin/env node
const fs=require('node:fs')
const [verb,...args]=process.argv.slice(2)
fs.appendFileSync('checks',JSON.stringify([verb,...args])+'\\n')
if (verb==='context') console.log('unix:///test.sock')
if (verb==='build') console.log('sha256:'+'1'.repeat(64))
if (verb==='create') console.log('c'.repeat(64))
if (verb==='run') process.exit(1)
`, {mode:0o700})
  f.catalog({expenses:{columns}})
  assert.equal(f.inspect().status,0)
  const r=f.run('check')
  assert.equal(r.status,1)
  assert.match(r.stderr,/Start HTTP/)
  const calls=readFileSync(lines,'utf8').trim().split('\n').map(s=>JSON.parse(s))
  const id='c'.repeat(64)
  assert.deepEqual(calls.map(c=>c[0]),['context','build','image','create','start','run','rm'])
  assert.ok(calls[3].includes('--network=none'))
  assert.ok(calls[5].includes('--network=container:'+id))
  assert.deepEqual(calls.at(-1),['rm','-fv',id])
  assert.doesNotMatch(JSON.stringify(calls),/secret|never-forward|5533/)
})

const ready = fileURLToPath(new URL('../../skills/goverun/scripts/ready.mjs',import.meta.url))

test('trial correlates two signed-in requests with the same profile and rejects HTTP-only ORM success', async t => {
  const {verifyTrial} = await import('../../cli/trial.mjs')
  const first = '00112233-4455-6677-8899-aabbccddeeff'
  const last = '11223344-5566-7788-99aa-bbccddeeff00'
  const users = {scope:'mapped',owner:'id'}
  const profile = {tables:{people:{...users,provision:{}}}}
  let visits = 0
  const server = createServer((req,res)=>{
    if (req.url === '/.goverun/login') return res.writeHead(204,{'set-cookie':'session=local'}).end()
    assert.equal(req.url,'/account')
    if (!req.headers.cookie) return res.writeHead(401).end()
    assert.equal(req.headers.cookie,'session=local')
    res.writeHead(200,{'x-goverun-trace':visits++ ? last : first}).end()
  })
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve))
  t.after(()=>server.close())
  const port = server.address().port
  const check = (schema,query) => {
    visits=0
    return verifyTrial(port,'test_shop','/account','http://test-shop.localhost:'+port+'/.goverun/login#fixture',schema,query)
  }
  await check(profile,(sql,vars)=>{
    assert.match(sql,/pooled\.bind/)
    assert.match(sql,/i\.customer_id::text=e\.authority->>'customer_id'/)
    assert.match(sql,/JOIN :"app"\.:"profile"/)
    assert.deepEqual(vars,{app:'test_shop',profile:'people',first,last,count:2})
    return true
  })
  assert.equal(visits,2)
  await assert.rejects(check(profile,()=>false),/same private profile/)
  await assert.rejects(check({tables:{people:users}},()=>true),/Manual mapping/)
  const direct = {tables:{rows:{scope:'user',owner:'user_id'}}}
  await assert.rejects(check(direct,()=>false),/committed SQL binding/)
  await assert.rejects(check({...direct,localSamples:{}},()=>true),/sample data/)
  await check(direct,()=>true)
  assert.equal(visits,1)
  await check(null,()=>assert.fail('HTTP-only trial queried PostgreSQL'))
})

test('a session URL or a link in another profile cannot qualify a default deployment', t => {
  const f = fixture(t)
  const home = fixture(t).dir
  f.catalog({expenses:{columns}})
  f.policy({appId:'claims',schema:'dev',version:2,tables:{expenses:{scope:'user',owner:'employee_id',select:['title']}}})
  const env = {HOME:home, PATH:f.dir+':'+process.env.PATH}
  const run = (args,extra={}) => spawnSync(process.execPath,[f.fixtureCLI,...args],{cwd:f.dir,env:{...env,...extra},encoding:'utf8'})
  const agent = {
    GOVERUN_HOME:join(home,'agent'),
    GOVERUN_DEV_DATABASE_URL:'postgresql://dev:secret%3Dtest@127.0.0.1:5533/app?sslmode=require'
  }
  assert.equal(run(['inspect','--link'],agent).status,0)
  assert.match(run(['check','--trial'],agent).stderr,/without GOVERUN_DEV_DATABASE_URL/)
  const fresh = run(['check','--trial'])
  assert.notEqual(fresh.status,0)
  assert.match(fresh.stderr,/No saved development link/)
  assert.doesNotMatch(fresh.stdout,/verified/)
  for (const flags of [['deploy','--trial'],['check','--trial','--app','another'],
    ['check','--trial','--server','https://invalid.invalid'],['check','--probe','/'],
    ...['//remote','https://remote','/.goverun/login','/../admin','/a?secret'].map(path => ['check','--trial','--probe',path])])
    assert.notEqual(run(flags).status,0)
})

test('the skill links in the default profile and verifies it in a second clean process', t => {
  const f=fixture(t)
  const home=fixture(t).dir
  f.catalog({expenses:{columns}})
  f.policy({appId:'claims',schema:'dev',version:2,tables:{expenses:{scope:'user',owner:'employee_id',select:['title']}}})
  const env={HOME:home,PATH:home+':'+f.dir+':'+process.env.PATH,GOVERUN_HOME:join(home,'agent'),
    GOVERUN_PROJECT:'agent',COMPOSE_PROJECT_NAME:'agent',GOVERUN_TOKEN:'temporary',
    GOVERUN_DEV_DATABASE_URL:'postgresql://dev:secret%3Dtest@127.0.0.1:5533/app?sslmode=require'}
  const run=(...args)=>spawnSync(process.execPath,[ready,...args],{cwd:f.dir,env,encoding:'utf8'})
  const launcher=join(home,'goverun')
  writeFileSync(launcher,'#!/bin/sh\necho "old CLI"\n',{mode:0o700})
  assert.match(run('--link').stderr,/Update the installed/)
  // Use real CLI inspection in each process. The package test exercises Docker.
  writeFileSync(launcher,[
    '#!/bin/sh','set -e',
    'test -z "$GOVERUN_HOME$GOVERUN_PROJECT$COMPOSE_PROJECT_NAME$GOVERUN_TOKEN"',
    'if [ "$1" = check ]; then',
    '  test "$*" = "check --trial --probe /expenses"',
    '  test -z "$GOVERUN_DEV_DATABASE_URL"',
    '  node "'+f.fixtureCLI+'" inspect',
    '  exit 13',
    'fi',
    'exec node "'+f.fixtureCLI+'" "$@"'
  ].join('\n'))
  const result=run('--link','--probe','/expenses')
  assert.notEqual(result.status,0)
  assert.match(result.stderr,/has not been verified/)
  assert.equal(result.stdout.match(/Checked the existing/g)?.length,2,result.stderr)
  assert.doesNotMatch(result.stdout+result.stderr,/secret|temporary|Local deployment verified/)
  assert.equal(readdirSync(join(home,'.goverun','sources')).length,1)
  assert.ok(!readdirSync(home).includes('agent'))
  assert.notEqual(run('--server','https://invalid.invalid').status,0)
  assert.notEqual(run('--link','--compose','db').status,0)
  assert.match(run('--link','--sample','file').stderr,/without --sample/)
  const fake = (output,account='') => writeFileSync(launcher,[
    '#!/bin/sh','if [ "$1" = check ]; then', 'echo "'+output+'"', 'exit 0', 'fi',
    'if [ "$1" = whoami ]; then', "echo '"+account+"'", 'exit 0', 'fi',
    'exec node "'+f.fixtureCLI+'" "$@"'
  ].join('\n'))
  fake('HTTP 200')
  assert.match(run().stderr,/has not been verified/)
  fake('Local deployment verified · temporary project removed')
  assert.match(run().stderr,/has not been verified/)
  const verified = 'Committed SQL binding verified\nLocal deployment verified · temporary project removed'
  fake(verified,'malformed secret')
  assert.match(run().stdout,/Local access unverified/)
  assert.doesNotMatch(run().stdout,/malformed|secret|Run goverun deploy/)
  fake(verified,'{"canDeployLocally":false}')
  assert.match(run().stdout,/administrator must sign in/)
  assert.doesNotMatch(run().stdout,/Run goverun deploy/)
  fake(verified,'{"canDeployLocally":true}')
  assert.match(run().stdout,/Local administrator verified. Run goverun deploy/)
  assert.equal(run().status,0)
  const people = {scope:'mapped',owner:'id',select:['name'],provision:{name:'displayName'}}
  f.policy({appId:'claims',schema:'dev',version:2,tables:{people}})
  assert.match(run().stderr,/has not been verified/)
  fake('Two committed SQL bindings · same private profile\nLocal deployment verified · temporary project removed')
  assert.equal(run().status,0)
  delete people.provision
  f.policy({appId:'claims',schema:'dev',version:2,tables:{people}})
  assert.match(run().stderr,/manual profile needs a verified identity link/)
})

test('console reads are scoped to a local project and never inherit credentials', t => {
  const f = fixture(t)
  f.policy({appId:'sales_app'})
  writeFileSync(join(f.dir,'docker'),String.raw`#!/usr/bin/env node
const [cmd,...args]=process.argv.slice(2)
if (process.env.GOVERUN_TOKEN || process.env.GOVERUN_DEV_DATABASE_URL) process.exit(1)
if (cmd==='context') console.log('unix:///test.sock')
else if (cmd==='ps') {
  if (!args.includes('label=com.docker.compose.project=gvrtest')) process.exit(1)
  const service=(n,name,state='running',port='',label='')=>
    console.log([String(n).repeat(64),name,state,'Up',port,label].join('\t'))
  service(1,'core','running','127.0.0.1:9292->9101/tcp')
  service(2,'postgres')
  service(3,'web-sales-app','running','','deployment')
  service(4,'web-other','exited')
} else if (cmd==='exec') {
  if (!args.includes('2'.repeat(64)) || !args.includes('app=sales_app')) process.exit(1)
  const sql = require('node:fs').readFileSync(0,'utf8')
  if (!/^BEGIN READ ONLY;/.test(sql) || !sql.endsWith('ROLLBACK;\n') || /new_record|old_record/.test(sql)) process.exit(1)
  if (sql.includes('orm_identities')) console.log(JSON.stringify({needsLink:true,
    users:[{user:'paul',invoke:true,linked:true,grants:['cart.read.own','cart.create.own']}]}))
  else if(sql.includes('json_agg')) {
    if (!args.includes('who=paul') || !args.includes('seconds=3600') || !args.includes('count=3')) process.exit(1)
    console.log(JSON.stringify([
      {kind:'decision',email:'paul@sales_app.test',allowed:false,permission:'app:sales_app:invoke'},
      {kind:'response',email:'paul@sales_app.test',details:{status:403}},
      {kind:'write',email:'paul@sales_app.test',action:'INSERT',details:{table:'cart\x1b[2J\n',record_id:'42'}}
    ]))
  } else console.log(JSON.stringify({registered:true,tables:[{name:'cart',scope:'mapped',owner:'customer_id',enforced:true}]}))
} else process.exit(1)
`,{mode:0o700})
  function result(...args) {
    const r=f.run(...args)
    assert.equal(r.status,0,r.stderr)
    return r.stdout
  }
  const apps=JSON.parse(result('ps','--json'))
  assert.equal(apps.length,1)
  assert.equal(apps[0].url,'http://sales-app.localhost:9292')
  assert.equal(apps[0].status,'degraded')
  assert.match(result('ls','-a'),/Stopped/)
  assert.match(result('describe'),/cart\s+Linked customer/)
  assert.match(result('access','sales-app','--user','paul'),/cart\s+Own rows\s+Yes\s+Yes\s+—\s+—/)
  const events=result('audit','--user','paul','--since','1h','-n','3')
  assert.equal(events.match(/Denied by Goverun/g).length,2)
  assert.match(events,/Forbidden response/)
  assert.match(events,/Created cart/)
  assert.doesNotMatch(events,/\x1b|secret|never-forward/)
  assert.match(f.run('describe','unknown').stderr,/goverun ps -a/)
})

test('console rejects invalid filters, remote Docker and ambiguous access commands', t => {
  const f=fixture(t)
  const marker=join(f.dir,'invoked')
  writeFileSync(join(f.dir,'docker'),'#!/bin/sh\ntouch "'+marker+'"\nexit 1\n',{mode:0o700})
  for (const args of [['audit','shop','--since','yesterday'],['audit','shop','--limit','0'],
    ['audit','shop','--denied','--changes'],['audit','shop','--trace','bad'],['audit','shop','--user','*'],
    ['ps','shop'],['ps','--server','https://invalid.invalid'],['describe','../shop'],
    ['logs','shop','--tail','-1'],['access','shop','--user','paul','editor'],['access','shop','editor','--json']])
    assert.notEqual(f.run(...args).status,0,args.join(' '))
  const r=spawnSync(process.execPath,[f.fixtureCLI,'ps'],{env:{PATH:f.dir+':'+process.env.PATH,GOVERUN_TEST_FIXTURES:'1',COMPOSE_PROJECT_NAME:'gvrtest',DOCKER_HOST:'tcp://remote.invalid'},encoding:'utf8'})
  assert.notEqual(r.status,0)
  assert.match(r.stderr,/local Docker socket/)
  assert.ok(!readdirSync(f.dir).includes('invoked'))
})

test('the company console shares local views and scopes requests to the signed-in origin', async t => {
  const {run,calls} = await company(t)
  const app = {app:'sales_app',status:'running',components:{connector:'configured'},replicas:{ready:1,desired:1,updated:1}}
  const reply = data => ({data,namespace:'tenant-a'})
  const result = await run(['ps'],reply([app,{...app,app:'paused',status:'stopped'}]),true)
  assert.match(result.stdout,/sales_app\s+Running 1\/1/)
  assert.doesNotMatch(result.stdout,/paused/)
  assert.match(result.stderr,/127.0.0.1.*tenant-a/)
  const all = await run(['ls','-a','--json'],reply([app]),true)
  assert.deepEqual(JSON.parse(all.stdout),[app])
  assert.equal(all.stderr,'')
  const description = await run(['describe','sales-app'],reply({...app,registered:true,metadataAvailable:true,
    tables:[{name:'orders',scope:'mapped',owner:'customer_id',enforced:true}]}))
  assert.match(description.stdout,/1 of 1 tables with forced RLS/)
  assert.match(description.stdout,/goverun access sales_app --server http:\/\/127[.]0[.]0[.]1:/)
  const account = 'lea+finance@example.org'
  const access = await run(['access',app.app,'--user',account],reply({app:app.app,needsLink:true,autoProvision:true,users:[
    {user:account,invoke:true,grants:['orders.read.own']}]}))
  assert.match(access.stdout,/Company accounts[\s\S]*Own rows/)
  assert.match(access.stdout,/Pending[\s\S]*first authorized use/)
  assert.doesNotMatch(access.stdout,/Missing|customer link is required/)
  const event = {app_id:app.app,kind:'decision',email:account,allowed:false,permission:'app:sales_app:invoke'}
  const denied = await run(['audit',app.app,'--user',account,'--denied','--since','1h','-n','3'],reply([event]),true)
  assert.match(denied.stdout,/Denied by Goverun/)
  const logs = await run(['logs',app.app,'-n','2'],reply([['stamp','pod','\u001b[31mhello\r\u202e']]))
  assert.match(logs.stdout,/hello/)
  assert.doesNotMatch(logs.stdout,/[\u001b\r\u202e]/)
  const path = '/api/v1/console/apps'
  assert.deepEqual(calls.map(c=>c[1]),[path,path,path+'/sales_app/describe',
    path+'/sales_app/access?who=lea%2Bfinance%40example.org',
    path+'/sales_app/audit?count=3&seconds=3600&who=lea%2Bfinance%40example.org&mode=denied',
    path+'/sales_app/logs?count=2'])
  assert.ok(calls.every(([method,,token,body])=>method==='GET' && token==='Bearer private-token' && !body))
})

test('the company console fails closed on redirection, errors and scope mismatches', async t => {
  const {run,calls} = await company(t)
  const hidden = err => !err.stdout && !/private-|docker/i.test(err.stderr)
  await assert.rejects(run(['ps'],res=>res.writeHead(307,{location:'/other'}).end()),hidden)
  for (const status of [401,403,404,409,503]) {
    await assert.rejects(run(['logs','shop'],res=>res.writeHead(status).end('private-error')),
      err=>hidden(err) && err.stderr.includes('HTTP '+status))
  }
  await assert.rejects(run(['audit','shop','--json'],{data:[{app_id:'other',details:'private-row'}]}),hidden)
  await assert.rejects(run(['describe','shop'],{data:{app:'other',url:'private-url'}}),hidden)
  await assert.rejects(run(['access','shop'],res=>res.end('private-token')),hidden)
  assert.equal(calls.length,9)
})

test('a company target never turns a local operation into a company grant or falls back to Docker', t => {
  const f = fixture(t)
  const marker = join(f.dir,'invoked')
  writeFileSync(join(f.dir,'docker'),'#!/bin/sh\ntouch "'+marker+'"\nexit 1\n',{mode:0o700})
  const env = {GOVERUN_SERVER:'https://tenant.invalid',GOVERUN_TOKEN:'private-token',PATH:f.dir+':'+process.env.PATH}
  for (const args of [['deploy'],['stop'],['access','shop','editor','paul'],['audit','shop','--raw'],
    ['ps','--server','https://other.invalid'],['logs','shop','--tail','1001'],['access','shop','--user','dev'],
    ['ps','--server='],['ps','--server','http://remote.invalid']]) {
    const reply = spawnSync(process.execPath,[cli,...args],{env,encoding:'utf8'})
    assert.equal(reply.status,1)
    assert.equal(reply.stdout,'')
    assert.doesNotMatch(reply.stderr,/private-token|Docker|Cannot reach/)
  }
  assert.ok(!readdirSync(f.dir).includes('invoked'))
})

test('interactive setup keeps required fields visible and retries only the password', () => {
  const script = `
    import { PassThrough } from 'node:stream'
    import { accountCommand } from './accounts.mjs'
    const input = new PassThrough()
    Object.defineProperty(process,'stdin',{value:input})
    input.isTTY=process.stderr.isTTY=true
    const submissions=[]
    globalThis.fetch=async (url,{body})=>{
      if(url.pathname.endsWith('/status')) return Response.json({policy:'passkey-preferred'})
      submissions.push(JSON.parse(body))
      return {ok:false,status:401}
    }
    const setup=accountCommand('setup',['--totp'],null).catch(error=>error)
    for (const answer of ['', 'Team', ' ', 'admin@example.org', 'private-key',
      '🦀'.repeat(7), 'é'.repeat(257), 'mismatch', 'different', 'café🔐abc', 'café🔐abc', '654321']) {
      input.write(answer+'\\r')
      await new Promise(resolve=>setImmediate(resolve))
    }
    const error=await setup
    const [data]=submissions
    if (submissions.length!==1 || data.organization!=='Team' || data.email!=='admin@example.org' ||
        data.token!=='private-key' || data.password!=='café🔐abc' || data.code!=='654321' ||
        !error.message.includes('HTTP 401')) throw new Error('Unexpected enrollment request')
  `
  for (const env of [{TERM:'xterm-256color'},{TERM:'xterm-256color',NO_COLOR:'1'},{TERM:'dumb'}]) {
    const {status,stderr}=spawnSync(process.execPath,['--input-type=module','-e',script],{
      cwd:new URL('../../cli/',import.meta.url), env, encoding:'utf8',timeout:5000
    })
    assert.equal(status,0,stderr)
    if (env.NO_COLOR || env.TERM==='dumb') assert.doesNotMatch(stderr,/\x1b\[[\d;]*m/)
    // Only the last redraw of each line remains visible.
    const lines=stderr.trimStart().split('\n').map(line=>line.split('\x1b[0J').at(-1).replace(/\x1b\[[\d;]*m/g,''))
    for (const line of lines.slice(0,2)) assert.match(line,/^\? Organization name: /)
    for (const line of lines.slice(2,4)) assert.match(line,/^\? Administrator email: /)
    assert.match(lines[4],/^\? Installation key \[hidden\]: /)
    const prompts=lines.filter(line=>line.startsWith('? '))
    assert.equal(prompts.filter(line=>line.startsWith('? Organization name:')).length,2)
    assert.equal(prompts.filter(line=>line.startsWith('? Administrator email:')).length,2)
    assert.equal(prompts.filter(line=>line.startsWith('? Installation key')).length,1)
    assert.equal(prompts.filter(line=>line.startsWith('? New password (8 characters minimum) [hidden]: ')).length,4)
    assert.equal(prompts.filter(line=>line.startsWith('? Confirm password [hidden]: ')).length,2)
    assert.equal(prompts.filter(line=>line.startsWith('? 6-digit code from your app')).length,1)
    if (env.NO_COLOR || env.TERM==='dumb') {
      assert.match(stderr,/Private setup key: [A-Z2-7]{32}\n/)
      assert.doesNotMatch(stderr,/Scan a QR code|[▀▄█]/)
    } else {
      assert.match(stderr,/Scan a QR code[\s\S]+[▀▄█][\s\S]+Enter for manual setup/)
      assert.doesNotMatch(stderr,/Private setup key|[A-Z2-7]{32}/)
    }
    assert.doesNotMatch(stderr,/otpauth:\/\//)
    assert.match(stderr,/Use at least 8 characters\./)
    assert.match(stderr,/Password is too long\./)
    assert.match(stderr,/Passwords do not match\./)
    assert.doesNotMatch(stderr,/private-key|🦀|é|mismatch|different|654321|512 bytes/)
  }
})

test('authenticator manual setup uses the same key as the QR and retries malformed codes', () => {
  const script = `
    import assert from 'node:assert/strict'
    import { authenticatorCode } from './authenticator.mjs'
    import { renderUnicodeCompact } from './vendor/uqr.mjs'
    const seed=Buffer.from('12345678901234567890')
    const secret='GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ'
    const uri='otpauth://totp/Goverun:admin%2Btest%40example.org?secret='+secret+'&issuer=Goverun'
    const qr=renderUnicodeCompact(uri,{border:4,boostEcc:true})
    for (const [columns,rows,scan] of [[90,40,true],[35,40,false],[90,15,false]]) {
      Object.assign(process.stderr,{columns,rows})
      let output=''
      process.stderr.write=chunk=>{output+=chunk;return true}
      const inputs=scan ? ['', '12ab56', '012 345'] : ['12ab56', '012 345']
      const code=await authenticatorCode('Admin+test@example.org',seed,async (label,hidden)=>{
        assert.ok(hidden && inputs.length)
        if (scan && inputs.length===3) {
          assert.ok(!output.includes(secret))
          assert.ok(output.replace(/\\x1b\\[[0-9;]*m/g,'').includes(qr))
        } else assert.ok(output.includes(secret))
        return inputs.shift()
      })
      assert.equal(code,'012345')
      assert.equal(output.includes('Scan a QR code'),scan)
      assert.ok(output.includes('Enter the 6 digits'))
      assert.ok(!output.includes('otpauth://'))
    }
  `
  const result=spawnSync(process.execPath,['--input-type=module','-e',script],{
    cwd:new URL('../../cli/',import.meta.url),env:{TERM:'xterm-256color'},encoding:'utf8',timeout:5000
  })
  assert.equal(result.status,0,result.stderr)
  assert.equal(result.stdout,'')
})

test('login opens the passkey page by default and keeps the verifier in the CLI', {skip:process.platform==='win32'}, async t => {
  const {dir}=fixture(t)
  const ticket='a'.repeat(43), verifier='b'.repeat(43), code='c'.repeat(43)
  const server=createServer(async (req,res)=>{
    let body=''
    for await(const chunk of req) body+=chunk
    const reply=data=>res.end(JSON.stringify(data))
    switch(req.url) {
      case '/api/v1/auth/mode': return reply({native:true})
      case '/api/v1/auth/native/status': return reply({passkeys:true,policy:'passkey-preferred'})
      case '/api/v1/auth/native/passkey/start':
        assert.deepEqual(JSON.parse(body),{action:'authenticate',purpose:'login'})
        return reply({ticket,verifier,origin:'http://localhost:'+server.address().port})
      case '/api/v1/auth/native/passkey/finish':
        assert.deepEqual(JSON.parse(body),{code,verifier})
        return reply({accessToken:'private-session',email:'admin@example.org'})
      default: res.writeHead(400).end()
    }
  })
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve))
  t.after(()=>server.close())
  const opener=join(dir,process.platform==='darwin'?'open':'xdg-open')
  writeFileSync(opener,'#!'+process.execPath+'\n'+`
    const url=new URL(process.argv[2])
    const [ticket,port,path]=url.hash.slice(1).split('.')
    if (url.pathname!=='/api/v1/auth/native/passkey' || url.href.includes('b'.repeat(43)) ||
        process.env.GOVERUN_HOME || ticket!=='a'.repeat(43)) process.exit(1)
    const base='http://127.0.0.1:'+port+'/'
    fetch(base+'wrong?code='+'c'.repeat(43)).then(res=>{
      if(res.status!==400) process.exit(1)
      return fetch(base+path+'?code='+'c'.repeat(43))
    }).then(res=>res.text())
  `,{mode:0o700})
  const env={GOVERUN_HOME:dir,GOVERUN_CORE_PORT:String(server.address().port),PATH:dir}
  const result=await promisify(execFile)(process.execPath,[cli,'login'],{env,timeout:6000})
  assert.equal(readFileSync(result.stdout.trim(),'utf8'),'private-session')
  assert.match(result.stderr,/Continue in your browser/)
  for(const secret of [ticket,verifier,code,'private-session']) assert.ok(!result.stderr.includes(secret))
})

function localInstallation(t) {
  const {dir,fixtureCLI} = fixture(t)
  const root = join(dir,'..'), profile = join(root,'.goverun')
  const session = join(dir,'sessions',createHash('sha256').update('http://127.0.0.1:9100').digest('hex'))
  const account = join(profile,'accounts.json')
  const write = (name,content='test')=>writeFileSync(join(dir,name),content)
  mkdirSync(join(profile,'shop'),{recursive:true})
  mkdirSync(join(dir,'sessions'))
  writeFileSync(account,'{}') // Existing installation without profile labels.
  writeFileSync(join(root,'compose.yaml'),'')
  writeFileSync(session,'local')
  write('sessions/company','unrelated')
  write('../.goverun/shop/app.yaml')
  write('../.goverun/shop/password')
  write('../.goverun/other.txt')
  write('../.goverun/bootstrap.key')
  write('../.goverun/start.log')
  write('containers','id '+account)
  write('db','gvrtest_postgres-data gvrtest postgres-data')
  writeFileSync(join(dir,'docker'),`#!/usr/bin/env node
const fs=require('node:fs')
const [verb,...args]=process.argv.slice(2)
process.chdir(process.env.HOME)
if (process.env.GOVERUN_TOKEN || process.env.DOCKER_HOST!=='unix:///test.sock') process.exit(1)
if (verb==='ps' || verb==='volume') {
  const name=verb==='ps'?'containers':'db'
  if (fs.existsSync(name)) process.stdout.write(fs.readFileSync(name))
} else if (verb==='compose' && args.includes('down') && args.includes('gvrtest')) {
  fs.writeFileSync('called',JSON.stringify(args))
  if (fs.existsSync('fail')) process.exit(1)
  fs.rmSync('containers',{force:true})
  if (args.includes('--volumes') && !fs.existsSync('busy')) fs.rmSync('db',{force:true})
} else process.exit(1)
`,{mode:0o700})
  const run = (args,extra={},command='down')=>spawnSync(process.execPath,[fixtureCLI,command,...args],{cwd:dir,encoding:'utf8',
    env:{HOME:dir,PATH:dir+':'+process.env.PATH,GOVERUN_HOME:dir,COMPOSE_PROJECT_NAME:'gvrtest',
      DOCKER_HOST:'unix:///test.sock',GOVERUN_TOKEN:'private',...extra}})
  return {dir,profile,account,session,run,write}
}

test('down keeps data and down -v resets only the selected installation', t=>{
  const {dir,profile,account,session,run}=localInstallation(t)
  assert.equal(run([]).status,0)
  assert.doesNotMatch(readFileSync(join(dir,'called'),'utf8'),/--volumes/)
  assert.equal(readFileSync(session,'utf8'),'local')
  assert.equal(readFileSync(account,'utf8'),'{}')
  const result=run(['--volumes','--yes'])
  assert.equal(result.status,0,result.stderr)
  assert.match(result.stdout,/goverun up/)
  assert.match(readFileSync(join(dir,'called'),'utf8'),/--volumes/)
  assert.deepEqual(readdirSync(profile),['other.txt'])
  assert.deepEqual(readdirSync(join(dir,'sessions')),['company'])
  assert.equal(readFileSync(join(dir,'Dockerfile'),'utf8'),'FROM scratch\n')
  assert.match(run(['-v','-y']).stdout,/No local installation/)
})

test('reset needs explicit consent and a matching local Docker project', t=>{
  const {dir,account,run,write}=localInstallation(t)
  const reset=['-v','--yes']
  assert.match(run(['-v']).stderr,/confirmation/)
  for (const flags of [['--yes'],['-v','--force'],['-v','shop'],['--server','https://server.example',...reset]])
    assert.equal(run(flags).status,1)
  assert.match(run(reset,{GOVERUN_SERVER:'https://server.example'}).stderr,/locally/)
  assert.match(run(reset,{DOCKER_HOST:'ssh://server'}).stderr,/local Docker socket/)
  write('containers','id /unrelated/compose.yaml')
  assert.match(run(reset).stderr,/does not match/)
  write('containers','')
  write('db','gvrtest_postgres-data gvrtest postgres-data another-profile')
  assert.match(run(reset).stderr,/does not match/)
  writeFileSync(account,JSON.stringify({'x-goverun':{project:'other',origin:'http://127.0.0.1:9100'}}))
  assert.match(run(reset).stderr,/does not match/)
  writeFileSync(account,'{invalid-private-key}')
  const invalid=run(reset)
  assert.match(invalid.stderr,/accounts.json/)
  assert.doesNotMatch(invalid.stderr,/invalid-private-key/)
  assert.ok(!readdirSync(dir).includes('called'))
  assert.equal(readFileSync(account,'utf8'),'{invalid-private-key}')
})

test('local lifecycle commands reject remote Docker and mismatched profiles', t=>{
  const {account,run}=localInstallation(t)
  for (const command of ['up','stop','deploy']) {
    assert.match(run([],{DOCKER_HOST:'ssh://server'},command).stderr,/local Docker socket/)
  }
  writeFileSync(account,JSON.stringify({'x-goverun':{project:'other',origin:'http://127.0.0.1:9100'}}))
  assert.match(run([],{},'up').stderr,/does not match/)
})

test('an empty Docker engine cannot replace or reset an initialized profile', t=>{
  const {dir,profile,account,session,run,write}=localInstallation(t)
  rmSync(join(profile,'bootstrap.key'))
  write('containers','')
  write('db','')
  assert.match(run(['-v','--yes']).stderr,/does not match/)
  assert.match(run([],{},'up').stderr,/does not match/)
  assert.equal(readFileSync(account,'utf8'),'{}')
  assert.equal(readFileSync(session,'utf8'),'local')
  assert.ok(!readdirSync(dir).includes('called'))
})

test('an interrupted first setup can still be reset before Docker created a volume', t=>{
  const {account,run,write}=localInstallation(t)
  write('containers','')
  write('db','')
  assert.equal(run(['-v','--yes']).status,0)
  assert.ok(!existsSync(account))
})

test('failed shutdown and a busy volume keep local credentials for retry', t=>{
  const {dir,account,session,run,write}=localInstallation(t)
  for(const name of ['fail','busy']){
    write(name)
    const result=run(['-v','-y'])
    assert.equal(result.status,1)
    assert.match(result.stderr,/credentials were kept/)
    assert.equal(readFileSync(session,'utf8'),'local')
    assert.equal(readFileSync(account,'utf8'),'{}')
    rmSync(join(dir,name))
  }
  assert.equal(run(['-v','--yes']).status,0)
})

test('a project link deploys only the clean CI commit to its selected server', async t => {
  const root = mkdtempSync(join(tmpdir(), 'goverun-link-'))
  t.after(() => rmSync(root,{recursive:true,force:true}))
  const cwd = join(root,'checkout')
  mkdirSync(cwd)
  const requests = []
  const server = createServer(async (req,res) => {
    let json = ''
    for await (const part of req) json += part
    requests.push({url:req.url, auth:req.headers.authorization, body:JSON.parse(json)})
    res.end(JSON.stringify({id:'job',state:'deployed'}))
  })
  await new Promise(resolve => server.listen(0,'127.0.0.1',resolve))
  t.after(() => server.close())
  const origin='http://127.0.0.1:'+server.address().port
  const env = {PATH:root+':'+process.env.PATH,HOME:root,GOVERUN_HOME:join(root,'config')}
  const run = (...args) => promisify(execFile)(process.execPath,[cli,...args],{env,cwd})
  const git = (...args) => execFileSync('git',args,{cwd,env,encoding:'utf8'}).trim()
  git('init','-q')
  git('-c','user.name=Local','-c','user.email=test@example.org','commit','--allow-empty','-qm','Initial')
  const commit = git('rev-parse','HEAD')
  const docker = join(root,'docker')
  const repository = 'registry.example.org/team/portal'
  writeFileSync(docker, [
    '#!/bin/sh','set -eu',
    'test "$4" = "'+repository+':'+commit+'"',
    'test -z "${GOVERUN_TOKEN:-}"',
    "echo '"+JSON.stringify({digest:image,manifests:[{digest:'sha256:'+'1'.repeat(64)}]})+"'"
  ].join('\n'), {mode:0o700})
  const link = (...args) => run('link','--server',origin,'--app','portal','--repository',...args)
  await assert.rejects(link(repository+':latest'), /repository without/)
  await link(repository)
  assert.deepEqual(readdirSync(cwd),['.git'])
  assert.match((await run('link')).stdout,/portal · http:/)
  await assert.rejects(link('registry.example.org/other'),/already linked/)
  await assert.rejects(run('deploy'),/Sign in/)
  env.GOVERUN_TOKEN='private'
  await assert.rejects(run('deploy'),/Set GOVERUN_SERVER/)
  env.GOVERUN_SERVER='https://other.invalid'
  await assert.rejects(run('deploy'),/differs/)
  env.GOVERUN_SERVER=origin
  await assert.rejects(run('deploy','--app','other'),/this link/)
  await assert.rejects(run('deploy','--image',image),/this link/)
  writeFileSync(join(cwd,'changed'),'local edits')
  await assert.rejects(run('deploy'),/local changes/)
  rmSync(join(cwd,'changed'))
  assert.equal(requests.length,0)
  assert.match((await run('deploy')).stdout,/job deployed/)
  assert.equal(requests.length,1)
  assert.equal(requests[0].url,'/api/v1/apps/portal/deployments')
  assert.equal(requests[0].auth,'Bearer private')
  assert.deepEqual(Object.keys(requests[0].body).sort(),['digest','requestId'])
  assert.equal(requests[0].body.digest,image)
  writeFileSync(docker,'#!/bin/sh\necho "{}"\n')
  await assert.rejects(run('deploy'),/immutable image digest/)
  const dir = join(env.GOVERUN_HOME,'projects')
  const file = join(dir,readdirSync(dir)[0])
  assert.equal(statSync(file).mode & 0o777,0o600)
  assert.ok(!readFileSync(file,'utf8').includes('private'))
  chmodSync(file,0o644)
  await assert.rejects(run('deploy'),/Unsafe project link/)
  await run('unlink')
  await assert.rejects(run('deploy'),/Link this directory/)
  assert.equal(requests.length,1)
})

test('linked source deployment needs Git only and binds the returned build to the deployment', async t => {
  const root = mkdtempSync(join(tmpdir(),'goverun-source-'))
  t.after(() => rmSync(root,{recursive:true,force:true}))
  const cwd = join(root,'project')
  mkdirSync(cwd)
  const env = {PATH:root+':'+process.env.PATH,HOME:root,GOVERUN_HOME:join(root,'config')}
  const run = (...args) => promisify(execFile)(process.execPath,[cli,...args],{env,cwd})
  const git = (...args) => execFileSync('git',args,{cwd,env,encoding:'utf8'}).trim()
  const commit = () => {
    git('add','.')
    git('-c','user.name=Local','-c','user.email=test@example.org','commit','-qm','application')
  }
  writeFileSync(join(root,'docker'),'#!/bin/sh\ntouch "$HOME/docker-called"\nexit 1\n',{mode:0o700})
  git('init','-q')
  writeFileSync(join(cwd,'Dockerfile'),'FROM scratch\nCOPY data /data\n')
  writeFileSync(join(cwd,'data'),Buffer.from([0,1,255]))
  writeFileSync(join(cwd,'.gitignore'),'.env\n')
  writeFileSync(join(cwd,'.env'),'sensitive')
  commit()
  const requests = []
  const buildId='00000000-0000-4000-8000-000000000001'
  let sha256, tamper=false, failure
  const server=createServer(async (req,res)=>{
    const parts=[]
    for await(const part of req) parts.push(part)
    const raw=Buffer.concat(parts)
    requests.push({url:req.url,body:raw.length ? JSON.parse(raw) : null})
    if (failure) return res.writeHead(failure).end()
    if (req.url.endsWith('/deployments')) return res.end(JSON.stringify({id:'job',state:'deployed'}))
    if (req.method==='POST') sha256=createHash('sha256').update(raw).digest('hex')
    res.end(JSON.stringify({id:buildId,state:'ready',sha256:tamper?'wrong':sha256,digest:image}))
  })
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve))
  t.after(()=>server.close())
  env.GOVERUN_SERVER='http://127.0.0.1:'+server.address().port
  env.GOVERUN_TOKEN='test-only'
  await run('link','--server',env.GOVERUN_SERVER,'--app','portal')
  assert.match((await run('deploy')).stdout,/job deployed/)
  assert.equal(requests.length,3)
  const {requestId}=requests[2].body
  assert.equal(requests[0].url,'/api/v1/apps/portal/deployments/builds/'+requestId)
  assert.equal(requests[0].body.commit,git('rev-parse','HEAD'))
  assert.equal((await run('source-hash',cwd)).stdout.trim(),sha256)
  assert.deepEqual(requests[0].body.files.map(f=>f[0]),['.gitignore','Dockerfile','data'])
  assert.deepEqual(requests[0].body.files[2],['data',false,'AAH/'])
  assert.equal(requests[1].url,'/api/v1/apps/portal/deployments/builds/'+buildId)
  assert.deepEqual(requests[2].body,{requestId,buildId,digest:image})
  assert.equal(existsSync(join(root,'docker-called')),false)
  for (const [status,hint] of [[403,/Deployment denied/],[502,/Upload unconfirmed/],[404,/Source builds are unavailable/]]) {
    failure=status
    await assert.rejects(run('deploy'),hint)
  }
  assert.equal(requests.length,6)
  failure=undefined
  tamper=true
  await assert.rejects(run('deploy'),/Build context mismatch/)
  git('add','-f','.env')
  commit()
  await assert.rejects(run('deploy'),/sensitive tracked path/)
  git('rm','-q','.env')
  writeFileSync(join(cwd,'secret.txt'),'-----BEGIN PRIVATE KEY-----')
  commit()
  await assert.rejects(run('deploy'),/private key/)
  assert.equal(requests.length,7)
})
