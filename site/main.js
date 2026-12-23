const $ = id => document.getElementById(id)
const still = matchMedia('(prefers-reduced-motion:reduce)').matches

const people = ['Léa', 'Paul', 'Nina', 'Sam']
const topics = ['Expenses', 'Orders', 'Absences', 'Invoices', 'Contracts', 'Inventory', 'Tickets', 'Bookings', 'Suppliers', 'Timesheets', 'Projects', 'Budgets', 'Payslips', 'Deliveries', 'Leads', 'Assets', 'Surveys', 'Visits']
const stacks = ['Java', 'Python', 'C#', 'React', 'Ruby', 'Node.js', 'PHP', 'Go', 'Next.js', 'Vue', 'Kotlin', 'Django', 'Spring', 'Angular', 'Rust', 'Laravel', 'TypeScript', 'Svelte']
const assistants = ['ChatGPT', 'Claude', 'Copilot', 'Gemini', 'Hermes', 'OpenClaw', 'Mistral', 'Codex', 'Cursor', 'Perplexity', 'OpenCode', 'n8n', 'Grok', 'LangChain', 'Cline', 'CrewAI', 'Windsurf', 'Goose']
const icon = tool => `logos/${tool.toLowerCase().replace('#', 'sharp').replace('.', '')}.svg`

// Apps and agents in a fixed but irregular order. Each one has its own tool.
const count = {app: 0, agent: 0}
const crowd = Array.from('011010011001100101100110011001011010', bit => {
  const kind = bit === '1' ? 'agent' : 'app'
  const i = count[kind]++
  const topic = topics[i]
  return {kind, revoked: false, x: 0, y: 0, ...kind === 'app'
    ? {tool: stacks[i], name: `${topic} app`, uses: 'Built with', person: 'Signed-in user', can: `Read and create own ${topic.toLowerCase()}`}
    : {tool: assistants[i], name: `${topic} agent`, uses: 'Uses', person: people[i % people.length], can: `Read ${topic.toLowerCase()}`}}
})

const size = 33
let columns, gap, rowGap, over, edge, width, held = still, open = null

function draw(c) {
  c.button.innerHTML = `<svg viewBox="0 0 11 11"><use href="#${c.revoked ? 'out' : c.kind}"/></svg><span class="plate"><img src="${icon(c.tool)}" alt=""></span>`
  c.button.setAttribute('aria-label', `${c.name}, ${c.uses.toLowerCase()} ${c.tool}${c.revoked ? ', access revoked' : ''}`)
  c.button.classList.toggle('out', c.revoked)
}

for (const c of crowd) {
  c.button = document.createElement('button')
  c.button.type = 'button'
  c.button.className = 'who'
  c.button.tabIndex = -1
  c.button.setAttribute('aria-haspopup', 'dialog')
  c.button.setAttribute('aria-expanded', 'false')
  c.button.addEventListener('click', () => open === c ? close() : show(c))
  draw(c)
  $('crowd').append(c.button)
}
crowd[0].button.tabIndex = 0

const place = c => { c.button.style.transform = `translate(${Math.round(c.x)}px,${Math.round(c.y)}px)` }
const slot = i => [
  Math.round((width - columns * gap + gap - size - over) / 2) + (i % columns) * gap,
  14 + Math.floor(i / columns) * rowGap + (rowGap - size) / 2,
]

function layout() {
  width = $('field').clientWidth
  const small = matchMedia('(max-width:800px)').matches
  columns = small ? 6 : 12
  over = small ? 9 : 14 // How far the logo sticks out on the right.
  edge = small ? 4 : 24
  rowGap = small ? 52 : 64
  gap = small ? Math.min(66, Math.floor((width - 60) / 6)) : Math.min(66, Math.floor((width - 110) / 12))
  crowd.forEach((c, i) => {
    if (held) [c.x, c.y] = slot(i)
    else c.x = Math.min(c.x, width - size - over)
    place(c)
  })
  brackets()
  if (open) position()
}

function brackets() {
  const closed = ((columns - 1) * gap + size + over) / 2 + edge
  $('field').style.setProperty('--half', `${held ? closed : Math.max(closed, Math.min(width / 2 - 30, closed + 160))}px`)
}

function tick() {
  let moving = !held
  const height = $('field').clientHeight - size
  crowd.forEach((c, i) => {
    let walking = !held && !c.revoked && c !== open
    if (held) {
      const [x, y] = slot(i)
      walking = Math.hypot(x - c.x, y - c.y) > 1
      if (walking) { c.x += (x - c.x) * .09; c.y += (y - c.y) * .09; moving = true } else [c.x, c.y] = [x, y]
    } else if (walking) {
      c.x += c.vx
      c.y += c.vy
      if (c.x < 0 || c.x > width - size - over) c.vx *= -1
      if (c.y < 0 || c.y > height) c.vy *= -1
      c.x = Math.max(0, Math.min(width - size - over, c.x))
      c.y = Math.max(0, Math.min(height, c.y))
    }
    c.button.classList.toggle('walk', walking && !c.revoked)
    place(c)
  })
  if (open) position()
  if (moving) requestAnimationFrame(tick)
}

function focusable(i) {
  crowd.forEach((c, n) => { c.button.tabIndex = n === i ? 0 : -1 })
}

function position() {
  const card = $('card')
  card.style.left = `${Math.max(12, Math.min(width - card.offsetWidth - 12, open.x + size / 2 - card.offsetWidth / 2))}px`
  card.style.top = `${open.y + size + 14}px`
}

function fill() {
  $('card-name').textContent = open.name
  $('card-uses').textContent = open.uses
  $('card-tool').textContent = open.tool
  $('card-logo').src = icon(open.tool)
  $('card-for').textContent = open.person
  $('card-can').textContent = open.revoked ? 'Nothing' : open.can
  $('card-state').textContent = open.revoked ? 'Access revoked. Next request blocked.' : ''
  $('revoke').textContent = open.revoked ? 'Restore access' : 'Revoke access'
}

function show(c) {
  if (open) open.button.setAttribute('aria-expanded', 'false')
  open = c
  c.button.setAttribute('aria-expanded', 'true')
  focusable(crowd.indexOf(c))
  fill()
  $('card').hidden = false
  position()
  $('revoke').focus({preventScroll: true})
}

function close(refocus = true) {
  if (!open) return
  open.button.setAttribute('aria-expanded', 'false')
  if (refocus) open.button.focus({preventScroll: true})
  open = null
  $('card').hidden = true
}

$('revoke').addEventListener('click', () => {
  open.revoked = !open.revoked
  draw(open)
  fill()
})
$('close').addEventListener('click', () => close())
document.addEventListener('keydown', event => { if (event.key === 'Escape') close() })
document.addEventListener('pointerdown', event => {
  if (open && !event.target.closest('#card,.who')) close(false)
})
$('crowd').addEventListener('keydown', event => {
  const step = {ArrowLeft: -1, ArrowRight: 1, ArrowUp: -columns, ArrowDown: columns}[event.key]
  if (!step) return
  event.preventDefault()
  const next = crowd.findIndex(c => c.button === event.target) + step
  if (next < 0 || next >= crowd.length) return
  focusable(next)
  crowd[next].button.focus()
})

layout()
// On arrival everyone runs around, then the brackets close and they line up.
if (!still) {
  for (const c of crowd) {
    c.x = Math.random() * (width - size - over)
    c.y = Math.random() * ($('field').clientHeight - size)
    c.vx = (Math.random() < .5 ? -1 : 1) * (.7 + Math.random() * 1.6)
    c.vy = (Math.random() - .5) * 2
  }
  requestAnimationFrame(tick)
  setTimeout(() => { held = true; brackets() }, 2500)
}
addEventListener('resize', layout)

$('copy').addEventListener('click', async () => {
  try {
    await navigator.clipboard.writeText($('command').textContent)
    $('copy').textContent = 'Copied'
    $('copied').textContent = 'Command copied'
    setTimeout(() => { $('copy').textContent = 'Copy'; $('copied').textContent = '' }, 2000)
  } catch {
    // No clipboard access: select the command so the visitor can copy it.
    getSelection().selectAllChildren($('command'))
  }
})
$('copy').hidden = false
