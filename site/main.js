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

// 2 requests travel in turn from Léa to Goverun. Only the allowed one reaches an app. Each stop shows its own answer.
{
  const map = document.querySelector('.map')
  const dot = map.querySelector('.dot')
  const bubble = map.querySelector('.bubble')
  const [typed, rest] = bubble.querySelectorAll('span')
  const requests = [
    {ask: '“Show me the salaries”', stops: ['lea', 'assistant', 'agent-payroll', 'confirm', 'verdict'], refused: 'lea', skipped: 'confirm', result: 'Denied'},
    {ask: '“Add my €84 train ticket”', stops: ['lea', 'assistant', 'agent-expenses', 'confirm', 'verdict', 'app-expenses'], result: 'Allowed'},
  ]
  const wait = ms => new Promise(done => setTimeout(done, ms))
  let current = 0, run = 0, visible = false

  const box = id => {
    const outer = map.getBoundingClientRect(), r = $(id).getBoundingClientRect()
    return {x: r.left - outer.left + r.width / 2, y: r.top - outer.top + r.height / 2, w: r.width / 2, h: r.height / 2}
  }
  // Right-angled route between 2 stops. Cards hide what runs under them. In a list, the line stops at the edge.
  // Lines that share a stretch must share their dots: they count from the common end, before or after the turn.
  const dotSpacing = 9
  const listed = id => /^(agent|app)-/.test(id)
  const dotted = (from, to) => {
    const a = box(from), b = box(to)
    const across = matchMedia('(min-width:1041px)').matches
    const [along, side, half] = across ? ['x', 'y', 'w'] : ['y', 'x', 'h']
    const turn = b[along] - b[half] - (across && listed(to) ? 26 : 18)
    const first = a[along] + (listed(from) ? a[half] + 6 : 0)
    const last = b[along] - (listed(to) ? b[half] + 6 : 0)
    const shared = listed(from) ? Math.abs(b[side] - a[side]) : 0
    const lead = Math.floor((turn - first + shared) / dotSpacing) * dotSpacing - shared + 1.5
    const points = [[turn - lead, a[side]], [turn, a[side]], [turn, b[side]], [last, b[side]]]
    return across ? points : points.map(([y, x]) => [x, y])
  }
  const [lines, trail] = map.querySelectorAll('.lines path')
  const toPath = parts => parts.map(points => 'M' + points.map(p => p.map(n => Math.floor(n) + .5)).join('L')).join('')
  const drawLines = () => {
    const ids = list => [...map.querySelectorAll(`#${list} li`)].map(item => item.id)
    const links = [['lea', 'assistant'], ...ids('agents').flatMap(id => [['assistant', id], [id, 'confirm']]),
      ['confirm', 'verdict'], ...ids('apps').map(id => ['verdict', id])]
    lines.setAttribute('d', toPath(links.map(link => dotted(...link))))
  }

  // The untyped end keeps its place, so the bubble never changes size.
  const say = length => {
    const {ask} = requests[current]
    typed.textContent = ask.slice(0, length)
    rest.textContent = ask.slice(length)
    bubble.classList.toggle('typing', length < ask.length)
  }
  const next = () => { current = (current + 1) % requests.length }

  const clear = () => {
    say(Infinity)
    bubble.setAttribute('aria-label', `${requests[current].ask} Ask another question`)
    dot.hidden = true
    trail.setAttribute('d', '')
    map.classList.remove('stopped')
    for (const stop of map.querySelectorAll('.stop,.many li')) stop.classList.remove('yes', 'refused', 'here', 'done', 'open')
    $('verdict').querySelector('strong').textContent = ''
  }
  const answer = (request, id) => {
    if (id === request.skipped) return
    if (id === 'verdict') {
      $(id).classList.add('done')
      $(id).querySelector('strong').textContent = request.result
      return
    }
    if (id.startsWith('app-')) return $(id).classList.add('open')
    const refused = request.refused === id
    $(id).classList.add(refused ? 'refused' : 'yes')
    if (refused) map.classList.add('stopped')
  }
  // Moves the dot along the route and colors the line behind it.
  const travel = (from, to, live) => new Promise(arrive => {
    const points = dotted(from, to), before = trail.getAttribute('d')
    const lengths = points.slice(1).map((p, i) => Math.hypot(p[0] - points[i][0], p[1] - points[i][1]))
    const total = lengths.reduce((sum, length) => sum + length)
    const time = Math.min(2000, Math.max(800, total * 3.6))
    let begin
    const step = now => {
      if (!live()) return arrive()
      begin ??= now
      let left = Math.min(1, (now - begin) / time) * total, i = 0
      while (i < lengths.length - 1 && left > lengths[i]) left -= lengths[i++]
      const part = lengths[i] ? left / lengths[i] : 0
      const at = [0, 1].map(axis => points[i][axis] + (points[i + 1][axis] - points[i][axis]) * part)
      dot.style.transform = `translate(${at[0]}px,${at[1]}px)`
      dot.hidden = false
      trail.setAttribute('d', before + toPath([[...points.slice(0, i + 1), at]]))
      if (now - begin < time) return requestAnimationFrame(step)
      dot.hidden = true
      arrive()
    }
    requestAnimationFrame(step)
  })
  const finish = () => {
    run++
    clear()
    const {stops} = requests[current]
    for (const id of stops) answer(requests[current], id)
    trail.setAttribute('d', toPath(stops.slice(1).map((id, i) => dotted(stops[i], id))))
  }
  const play = async () => {
    const mine = ++run, live = () => mine === run
    while (live()) {
      const request = requests[current]
      clear()
      for (let i = 0; i <= request.ask.length; i++) {
        say(i)
        await wait(35)
        if (!live()) return
      }
      await wait(500)
      for (const [i, id] of request.stops.entries()) {
        if (!live()) return
        if (i) await travel(request.stops[i - 1], id, live)
        if (!live()) return
        if (id === request.skipped) continue
        $(id).classList.add('here')
        answer(request, id)
        await wait(i === request.stops.length - 1 ? 4500 : 800)
        if (!live()) return
        $(id).classList.remove('here')
      }
      next()
    }
  }
  const start = () => {
    if (still) finish()
    else if (visible) play()
    else { run++; clear() }
  }

  drawLines()
  // A new size moves the cards: redraw the lines and replay from a clean state.
  let width = map.clientWidth
  new ResizeObserver(() => {
    drawLines()
    if (width === map.clientWidth) return
    width = map.clientWidth
    start()
  }).observe(map)
  document.fonts.ready.then(() => { drawLines(); if (still) start() })
  bubble.addEventListener('click', () => {
    next()
    if (still) finish()
    else play()
  })
  new IntersectionObserver(([entry]) => { visible = entry.isIntersecting; start() }, {threshold: .4}).observe(map)
}
