// Disposable Compose fixture. Only the test driver chooses synthetic subjects.
import { createHash, generateKeyPairSync, randomUUID, sign } from 'node:crypto'
import { createServer } from 'node:http'

const issuer = 'http://identity:9340'
const { privateKey, publicKey } = generateKeyPairSync('rsa', {modulusLength:2048})
const encode = value => Buffer.from(JSON.stringify(value)).toString('base64url')
const codes = new Map()
const discovery = {
  issuer, authorization_endpoint: issuer+'/authorize', token_endpoint: issuer+'/token',
  jwks_uri: issuer+'/keys', response_types_supported: ['code'],
  subject_types_supported: ['public'], id_token_signing_alg_values_supported: ['RS256']
}
createServer(async (req,res) => {
  const { pathname, searchParams: query } = new URL(req.url, issuer)
  const reply = (status,value={}) => {
    res.writeHead(status, {'Content-Type':'application/json'})
    res.end(JSON.stringify(value))
  }
  if (pathname === '/.well-known/openid-configuration') return reply(200,discovery)
  if (pathname === '/keys') return reply(200,{keys:[{
    ...publicKey.export({format:'jwk'}),kid:'local',alg:'RS256',use:'sig'
  }]})
  if (pathname === '/authorize') {
    const sub = req.headers['x-test-user']
    if (!['director','paul','replacement','Renard','renard'].includes(sub) || query.get('client_id') !== 'trial' ||
        query.get('code_challenge_method') !== 'S256' || !query.get('nonce') ||
        query.get('redirect_uri') !== 'http://control:9100/api/v1/auth/oidc/callback') return reply(400)
    const code = randomUUID()
    codes.set(code,{sub,nonce:query.get('nonce'),challenge:query.get('code_challenge')})
    const callback = new URL(query.get('redirect_uri'))
    callback.searchParams.set('code',code)
    callback.searchParams.set('state',query.get('state'))
    res.writeHead(302,{Location:callback.href})
    return res.end()
  }
  if (req.method !== 'POST' || pathname !== '/token') return reply(404)
  const basic = Buffer.from('trial:'+process.env.TEST_CLIENT_SECRET).toString('base64')
  if (req.headers.authorization !== 'Basic '+basic) return reply(401)
  let body = ''
  for await (const chunk of req) body+=chunk
  const form = new URLSearchParams(body)
  const state = codes.get(form.get('code'))
  codes.delete(form.get('code'))
  if (!state || createHash('sha256').update(form.get('code_verifier')||'').digest('base64url') !== state.challenge)
    return reply(400)
  const {sub,nonce} = state
  const email = (sub === 'replacement' ? 'director' : sub)+'@trial.invalid'
  const now = Math.floor(Date.now()/1000)
  const payload = encode({alg:'RS256',kid:'local'})+'.'+encode({
    iss:issuer,aud:'trial',sub,email,email_verified:true,iat:now,exp:now+60,nonce
  })
  const jwt = payload+'.'+sign('RSA-SHA256',Buffer.from(payload),privateKey).toString('base64url')
  reply(200,{access_token:randomUUID(),token_type:'Bearer',id_token:jwt})
}).listen(9340,'0.0.0.0')
