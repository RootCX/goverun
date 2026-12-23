import { test } from 'node:test'
import { strict as assert } from 'node:assert'
import { spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { isLocalEngine } from '../../cli/docker.mjs'
import { within, verifyWindowsAccess, windows } from '../../cli/platform.mjs'
import { linkSource, localSource } from '../../cli/source.mjs'
import { accessToken, saveSession } from '../../cli/remote.mjs'

test('only Windows Docker Desktop local Linux endpoints are eligible for inspection', () => {
  for (const host of ['npipe:////./pipe/docker_engine','npipe:////./pipe/dockerDesktopLinuxEngine']) {
    assert.ok(isLocalEngine(host,'win32'))
    assert.ok(!isLocalEngine(host,'linux'))
  }
  for (const host of ['npipe:////server/pipe/docker_engine','npipe:////./pipe/custom',
    'npipe:////./pipe/dockerDesktopWindowsEngine','npipe:////./pipe/docker_engine/other',
    'npipe:////./pipe/docker_engine\n','ssh://remote','tcp://127.0.0.1:2375','unix:///tmp/docker.sock'])
    assert.ok(!isLocalEngine(host,'win32'))
})

test('Windows native profile protects project links, sessions and development credentials', {skip:!windows}, t => {
  const temp = mkdtempSync(join(tmpdir(),'goverun windows '))
  const profile = join(temp,'Private & local')
  const app = join(temp,'Léa shop')
  const previous = {...process.env}
  t.after(()=>{
    process.env = previous
    rmSync(temp,{recursive:true,force:true})
  })
  for (const key of Object.keys(process.env)) if (/^(GOVERUN_|DOCKER_|COMPOSE_)/i.test(key)) delete process.env[key]
  process.env.GOVERUN_HOME = profile
  mkdirSync(app)
  const cli = fileURLToPath(new URL('../../cli/bin.mjs',import.meta.url))
  const run = (...args) => spawnSync(process.execPath,[cli,...args],{cwd:app,encoding:'utf8',timeout:30000})
  const server = new URL('https://team.example.org')
  const link = run('link','--server',server.origin,'--app','shop')
  assert.equal(link.status,0,link.stderr)
  assert.match(run('link').stdout,/shop .*team\.example\.org/)
  assert.ok(within(app.toUpperCase(),join(app,'private')))
  assert.ok(!within(app,app+'2'))
  const url = 'postgresql://test@127.0.0.1/shop'
  linkSource(app,'shop',url)
  assert.equal(localSource(app,'shop').source,url)
  const session = saveSession(server,'private-test-session')
  assert.equal(accessToken(server),'private-test-session')
  verifyWindowsAccess(profile)
  verifyWindowsAccess(session,true)
  const junction = join(profile,'redirect')
  symlinkSync(app,junction,'junction')
  assert.throws(()=>verifyWindowsAccess(profile),/private local NTFS/)
  rmSync(junction,{recursive:true})
  assert.ok(existsSync(app))
  const grant = spawnSync(join(process.env.SystemRoot,'System32','icacls.exe'),[session,'/grant','*S-1-1-0:R'])
  assert.equal(grant.status,0)
  assert.throws(()=>verifyWindowsAccess(session,true),/private Windows key/)
  const blocked = run('link')
  assert.equal(blocked.status,1)
  assert.match(blocked.stderr,/private local NTFS/)
  assert.doesNotMatch(blocked.stderr+blocked.stdout,/private-test-session/)
})

test('Windows CLI rejects remote engines without creating an organization', {skip:!windows}, t => {
  const dir = mkdtempSync(join(tmpdir(),'goverun-test-'))
  t.after(()=>rmSync(dir,{recursive:true,force:true}))
  const cli = fileURLToPath(new URL('../../cli/bin.mjs',import.meta.url))
  const profile = join(dir,'private')
  const env = {...process.env,GOVERUN_HOME:profile,DOCKER_HOST:'npipe:////remote/pipe/docker_engine'}
  for (const key of Object.keys(env)) if (/^(DOCKER_CONTEXT|GOVERUN_SERVER|GOVERUN_TOKEN)$/i.test(key)) delete env[key]
  writeFileSync(join(dir,'docker.exe'),'not a trusted executable')
  const result = spawnSync(process.execPath,[cli,'up'],{cwd:dir,env,encoding:'utf8',timeout:30000})
  assert.equal(result.status,1,result.stderr)
  assert.match(result.stderr,/local Docker socket/)
  assert.ok(!existsSync(join(profile,'.goverun','accounts.json')))
})
