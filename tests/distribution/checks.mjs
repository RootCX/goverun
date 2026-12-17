import { test } from 'node:test'
import { strict as assert } from 'node:assert'
import { execFileSync, spawnSync } from 'node:child_process'
import { fileURLToPath } from 'node:url'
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
