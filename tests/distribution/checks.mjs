import { test } from 'node:test'
import { strict as assert } from 'node:assert'
import { execFileSync, spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { chmodSync, copyFileSync, mkdirSync, readdirSync, statSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createServer } from 'node:http'
import { remote } from '../../cli/remote.mjs'

const cli = fileURLToPath(new URL('../../cli/bin.mjs', import.meta.url))
const image = 'sha256:' + 'a'.repeat(64)

test('CLI validates names and remote targets before invoking Docker', () => {
  assert.match(execFileSync(process.execPath,[cli,'--help'],{ encoding:'utf8' }), /goverun demo.*[\s\S]*goverun init[\s\S]*deploy/)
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

const column = (name, type, required = true) => ({ name, type, required, default: null })
const columns = [column('employee_id','uuid'), column('id','uuid'), column('title','text')]

function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), 'goverun-inspect-'))
  t.after(() => rmSync(dir, {recursive:true, force:true}))
  const file = join(dir,'governance.json')
  const env = {
    PATH: dir + ':' + process.env.PATH,
    HOME: dir,
    GOVERUN_DEV_DATABASE_URL: 'postgresql://dev:secret%3Dtest@127.0.0.1:5533/app?sslmode=require',
    GOVERUN_TOKEN: 'never-forward'
  }
  writeFileSync(join(dir,'psql'), `#!/usr/bin/env node
const fs = require('node:fs')
const sql = fs.readFileSync(0,'utf8')
if (process.argv.join().includes('secret') || !process.argv.includes('source=dev')
    || process.env.PGPASSWORD !== 'secret=test' || process.env.PGSSLMODE !== 'require'
    || process.env.GOVERUN_TOKEN || process.env.GOVERUN_DEV_DATABASE_URL
    || !sql.includes('BEGIN READ ONLY;') || !sql.includes('pg_catalog')) process.exit(1)
process.stdout.write(fs.readFileSync('catalog.json'))
`, {mode:0o700})
  const run = (...args) => spawnSync(process.execPath,[cli, ...args],{cwd:dir,env,encoding:'utf8'})
  const catalog = tables => writeFileSync(join(dir,'catalog.json'), JSON.stringify(tables))
  const policy = obj => writeFileSync(file, JSON.stringify(obj))
  const inspect = () => run('inspect','--app','claims','--schema','dev')
  const read = () => JSON.parse(readFileSync(file,'utf8'))
  writeFileSync(join(dir,'Dockerfile'),'FROM scratch\n')
  return {dir,run,catalog,inspect,read,policy}
}

test('inspection reads catalog facts locally and never overwrites an existing policy', t => {
  const f = fixture(t)
  f.catalog({expenses:{columns}, alembic_version:{columns}, view:{columns,unsupported:true},
    unsupported:{columns:[...columns, column('computed','unknown')]}})
  const r = f.inspect()
  assert.equal(r.status,0,r.stderr)
  assert(!/secret|never-forward/.test(r.stdout+r.stderr))
  const expected = {appId:'claims',schema:'dev',tables:{
    expenses:{owner:'employee_id',select:[],insert:[],update:[],delete:false}
  }}
  assert.deepEqual(f.read(),expected)
  expected.tables.expenses.select = ['title']
  f.policy(expected)
  assert.match(f.inspect().stderr,/already exists/)
  assert.deepEqual(f.read(),expected)
  writeFileSync(join(f.dir,'manifest.json'),'{}')
  assert.match(f.run('deploy').stderr,/either manifest.json or governance.json/)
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

test('links stay private, project-specific, and opt-in for local deployments', t => {
  const f = fixture(t)
  const home = mkdtempSync(join(tmpdir(), 'goverun-home-'))
  t.after(() => rmSync(home, {recursive:true, force:true}))
  const run = (args,extra={},cwd=f.dir) => spawnSync(process.execPath,[cli,...args],{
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
  assert.match(run(['deploy'],{},other).stderr,/Set GOVERUN_DEV_DATABASE_URL/)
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
})

test('the quickstart and all three source charts match the CLI release', () => {
  const read = path => readFileSync(new URL('../../' + path, import.meta.url), 'utf8')
  const { version } = JSON.parse(read('cli/package.json'))
  assert.ok(read('README.md').includes('npx goverun@' + version + ' demo'))
  for (const [dir, name] of [['chart', 'goverun'], ['workload', 'goverun-workload'], ['database', 'goverun-database']]) {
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
    assert.deepEqual(readdirSync(dir).sort(), ['docker', 'playground'])
    assert.deepEqual(readdirSync(join(dir,'playground')).sort(), ['agent','core.ts','expenses','server.ts'])
    for (const name of ['playground', 'playground/agent', 'playground/expenses'])
      assert.equal(mode(join(dir,name)), 0o755)
    for (const name of ['docker/operator.ts', 'docker/web.ts', 'playground/agent/index.ts', 'playground/agent/agent.json', 'playground/expenses/manifest.json', 'playground/core.ts', 'playground/server.ts']) {
      assert.equal(mode(join(dir,name)), 0o444)
      assert.deepEqual(readFileSync(join(dir,name)), readFileSync(join(source,name)))
    }
  } finally {
    process.umask(previous)
  }
})
