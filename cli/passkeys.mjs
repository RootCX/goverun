import { join } from 'node:path'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { createServer } from 'node:http'

const token = /^[\w-]{43}$/
const endpoint = 'auth/native/passkey/'

function openBrowser(url,manual) {
  function show() {
    console.error('Open this private link on this computer within three minutes.\n'+url)
  }
  if (manual) return show()
  console.error('Continue in your browser. If it does not open, retry with --no-browser.')
  const [cmd,...args]=process.platform==='darwin' ? ['open'] :
    process.platform==='win32' ? [join(process.env.SystemRoot,'System32','rundll32.exe'),'url.dll,FileProtocolHandler'] : ['xdg-open']
  const env=Object.fromEntries(Object.entries(process.env).filter(([k])=>!/^(GOVERUN_|ROOTCX_)/i.test(k)))
  const child=spawn(cmd,[...args,url],{stdio:'ignore',env})
  child.unref()
  child.once('error',show)
  child.once('exit',code=>{if(code!==0)show()})
}

function page(res,message) {
  res.writeHead(200,{'content-type':'text/html; charset=utf-8','cache-control':'no-store',
    'referrer-policy':'no-referrer','connection':'close',
    'content-security-policy':"default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'"})
  res.end('<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1">'+
    '<title>Goverun</title><body style="font:16px system-ui;color:#141b2a;text-align:center;padding:18vh 5vw">'+
    '<b style="color:#145ee6">[ &nbsp; ]</b> <b>Goverun</b><h1>'+message+'</h1>Return to your terminal. You can close this tab.')
}

// Only the CLI has the verifier. Only a browser on this machine can deliver
// the second, short-lived code to this listener.
async function exchange(server,{ticket,origin,verifier},manual,request) {
  const expected = new URL(server.origin)
  if (expected.protocol==='http:') expected.hostname='localhost'
  if (origin!==expected.origin || !token.test(ticket) || !token.test(verifier))
    throw new Error('Check the passkey origin configured on Core. It must match your server.')
  const path='/'+randomBytes(32).toString('base64url')
  const listener=createServer()
  listener.listen(0,'127.0.0.1')
  await once(listener,'listening')
  const {port}=listener.address()
  const url=origin+'/api/v1/auth/native/passkey#'+ticket+'.'+port+'.'+path.slice(1)
  let timer
  try {
    return await new Promise((resolve,reject)=>{
      timer=setTimeout(()=>reject(new Error('Passkey request expired. Run the command again.')),180000)
      let processing=false
      listener.on('request',async(req,res)=>{
        const [target,query]=req.url.split('?')
        const params=new URLSearchParams(query)
        const code=params.get('code')
        if (processing || req.method!=='GET' || req.headers.host!=='127.0.0.1:'+port ||
            target!==path || (!token.test(code) && params.get('cancel')!=='1'))
          return res.writeHead(400).end()
        processing=true
        if (!code) {
          page(res,'Request cancelled')
          return reject(new Error('Passkey request cancelled.'))
        }
        try {
          const result=await request(server,endpoint+'finish',{verifier,code})
          page(res,result.ticket?'Identity verified':'You’re signed in')
          resolve(result)
        } catch(error) {
          page(res,'Could not complete the request')
          reject(error)
        }
      })
      openBrowser(url,manual)
    })
  } finally {
    clearTimeout(timer)
    listener.close()
    listener.closeIdleConnections()
  }
}

export async function passkey(server,data,manual,request) {
  const upgrading=data.addPasskey===true
  const start=await request(server,upgrading?'auth/native/login':endpoint+'start',data)
  const result=await exchange(server,start,manual,request)
  if (!result.ticket) return result
  console.error('Now choose another authenticator to save your backup passkey.')
  return exchange(server,result,manual,request)
}
