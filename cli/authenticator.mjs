import { renderUnicodeCompact } from './vendor/uqr.mjs'

function base32(bytes) {
  const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'
  let out='',bits=0,value=0
  for (const byte of bytes) {
    value=(value<<8)|byte
    bits+=8
    while (bits>=5) { bits-=5; out+=alphabet[(value>>>bits)&31] }
  }
  return out
}

function enrollmentQR(email,secret) {
  const { columns=80, rows=40 }=process.stderr
  if (process.env.TERM==='dumb' || 'NO_COLOR' in process.env || email.length>254) return

  // The otpauth defaults match Core: SHA-1, six digits, 30 seconds.
  const label=encodeURIComponent(email.toLowerCase().toWellFormed())
  const uri='otpauth://totp/Goverun:'+label+'?secret='+secret+'&issuer=Goverun'
  const lines=renderUnicodeCompact(uri,{border:4,boostEcc:true}).split('\n')
  // Leave room for the prompt. Wrapped rows would corrupt the code.
  if (lines[0].length>=columns || lines.length>=rows) return
  // The compact renderer uses white half-blocks on black, even on a light terminal.
  return lines.map(line=>'\x1b[97;40m'+line+'\x1b[0m').join('\n')
}

export async function authenticatorCode(email,key,ask) {
  const secret=base32(key)
  const qr=enrollmentQR(email,secret)
  process.stderr.write('\nSet up two-factor authentication\nOpen an app like Google Authenticator on your phone and tap +.\n')
  if (qr) process.stderr.write('Choose "Scan a QR code" and scan below. Keep this code private.\n\n'+qr+'\n')

  let manual=!qr
  function showKey() {
    process.stderr.write('Choose "Enter a setup key" and select "Time based".\n'+
      'Account name: Goverun\nPrivate setup key: '+secret+'\n\n')
  }
  if (manual) showKey()
  for (;;) {
    const prompt=manual ? '6-digit code from your app' : '6-digit code from your app (Enter for manual setup)'
    const code=(await ask(prompt,true)).replace(/\s/g,'')
    if (/^\d{6}$/.test(code)) return code
    if (!manual && !code) {
      manual=true
      showKey()
    } else console.error('Enter the 6 digits shown for Goverun in your authenticator app.')
  }
}
