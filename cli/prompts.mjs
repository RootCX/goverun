import { emitKeypressEvents } from 'node:readline'
import { createInterface } from 'node:readline/promises'
import { stdin, stderr } from 'node:process'
import { inputPrompt, paint } from './display.mjs'

export const interactive = () => stdin.isTTY && process.stdout.isTTY && stderr.isTTY &&
  process.env.TERM !== 'dumb' && !process.env.CI

export function choose(question, choices) {
  let index = 0
  const width = Math.max(12,(stderr.columns || 80)-7)
  const lines = choices.map(([title,hint]) => {
    const rows = []
    for (const text of [title,hint]) {
      if (!text) continue
      let line = ''
      for (const word of text.split(' ')) {
        if (line && line.length+word.length+1>width) {
          rows.push(line)
          line=''
        }
        line+=(line?' ':'')+word
      }
      rows.push(line)
    }
    return rows
  })
  const clear = '\x1b['+lines.reduce((n,rows)=>n+rows.length,0)+'A\x1b[J'
  function draw() {
    stderr.write(lines.map(([first,...rest],i) => {
      const row = (i===index?'❯ ':'  ')+(i+1)+'  '+first
      return [i===index?paint('cyan',row,stderr):row,...rest.map(line=>'     '+paint('dim',line,stderr))].join('\n')
    }).join('\n')+'\n')
  }
  stderr.write('\n'+paint('bold',question,stderr)+'\n')
  stderr.write(paint('dim','↑ ↓ move   Enter select   Esc exit',stderr)+'\n\n')
  draw()
  emitKeypressEvents(stdin)
  return new Promise(resolve => {
    const raw = stdin.isRaw
    function keypress(_, key) {
      if (key.name === 'up' || key.name === 'down') {
        index = (index + (key.name === 'up' ? -1 : 1) + choices.length) % choices.length
        stderr.write(clear)
        draw()
        return
      }
      if (/^[1-9]$/.test(key.name) && Number(key.name)<=choices.length) index = Number(key.name)-1
      else if (key.name === 'escape' || key.name === 'q' || key.ctrl && ['c','d'].includes(key.name)) index = -1
      else if (key.name !== 'return' && key.name !== 'enter') return
      stdin.off('keypress',keypress)
      stdin.setRawMode(raw)
      stdin.pause()
      stderr.write(clear+(index<0?'':paint('cyan','› '+choices[index][0],stderr)+'\n\n'))
      resolve(index)
    }
    stdin.on('keypress',keypress)
    stdin.setRawMode(true)
    stdin.resume()
  })
}

export async function ask(label, fallback='') {
  const rl = createInterface({input:stdin,output:stderr,historySize:0})
  try { return (await rl.question(inputPrompt(label+(fallback?' ['+fallback+']':'')))).trim() || fallback }
  finally { rl.close() }
}

export async function confirm(label) {
  for (;;) {
    const reply = await ask(label+' [y/N]')
    if (/^(y|yes)$/i.test(reply)) return true
    if (/^(n|no)?$/i.test(reply)) return false
    console.error('Enter y or n.')
  }
}
