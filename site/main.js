const $ = id => document.getElementById(id)
const still = matchMedia('(prefers-reduced-motion:reduce)').matches

const people = ['Emily', 'Jason', 'Sarah', 'Sam']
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

{
  const platforms = document.querySelector('.platforms')
  const command = $('install-command')
  const shell = command.textContent
  const copy = $('copy')
  const feedback = $('copied')
  let timer

  function resetCopy() {
    clearTimeout(timer)
    copy.classList.remove('copied')
    copy.querySelector('span').textContent = 'Copy'
    feedback.classList.add('sr')
    feedback.textContent = ''
  }

  function showPlatform(value) {
    const windows = value === 'windows'
    command.textContent = windows ? command.dataset.powershell : shell
    command.parentElement.classList.toggle('windows', windows)
    copy.title = windows ? 'Copy PowerShell command' : 'Copy shell command'
    resetCopy()
  }

  const os = navigator.userAgentData?.platform || navigator.platform || ''
  const windows = /^win/i.test(os) || /Windows/i.test(navigator.userAgent)
  const linux = /linux/i.test(os) || /Linux/i.test(navigator.userAgent)
  const selected = windows ? 'windows' : linux ? 'linux' : 'mac'
  platforms.querySelector(`[value="${selected}"]`).checked = true
  showPlatform(selected)
  platforms.addEventListener('change', event => showPlatform(event.target.value))
  platforms.hidden = false
  copy.hidden = false

  copy.addEventListener('click', async () => {
    const text = command.textContent
    resetCopy()
    try {
      await navigator.clipboard.writeText(text)
      if (text !== command.textContent) return
      copy.classList.add('copied')
      copy.querySelector('span').textContent = 'Copied'
      feedback.textContent = 'Install command copied'
    } catch {
      if (text !== command.textContent) return
      getSelection().selectAllChildren(command)
      feedback.classList.remove('sr')
      feedback.textContent = 'Command selected. Use your device’s Copy action.'
    }
    timer = setTimeout(resetCopy, 2000)
  })
}

// 2 requests travel in turn from Emily to Goverun. Only the allowed one reaches an app. Each stop shows its own answer.
{
  const map = document.querySelector('.map')
  const dot = map.querySelector('.dot')
  const bubble = map.querySelector('.bubble')
  const [typed, rest] = bubble.querySelectorAll('span')
  const requests = [
    {ask: '“Show me the salaries”', stops: ['emily', 'assistant', 'agent-payroll', 'confirm', 'verdict'], refused: 'emily', skipped: 'confirm', result: 'Denied'},
    {ask: '“Add my €84 train ticket”', stops: ['emily', 'assistant', 'agent-expenses', 'confirm', 'verdict', 'app-expenses'], result: 'Allowed'},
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
    const links = [['emily', 'assistant'], ...ids('agents').flatMap(id => [['assistant', id], [id, 'confirm']]),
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
    const time = Math.min(1100, Math.max(550, total * 2.2))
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
        await wait(25)
        if (!live()) return
      }
      await wait(350)
      for (const [i, id] of request.stops.entries()) {
        if (!live()) return
        if (i) await travel(request.stops[i - 1], id, live)
        if (!live()) return
        if (id === request.skipped) continue
        $(id).classList.add('here')
        answer(request, id)
        await wait(i === request.stops.length - 1 ? 2300 : 500)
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

// Shared by the demonstrations below: a loop that runs only on screen, a pointer, a current caption and a dot.
const demonstration = (stage, steps) => {
  let run = 0, visible = false
  const play = async () => {
    const mine = ++run
    for (let i = 0; ; i = (i + 1) % steps.length) {
      const [act, duration] = steps[i]
      act()
      await new Promise(done => setTimeout(done, duration))
      if (mine !== run) return
    }
  }
  new IntersectionObserver(([entry]) => {
    if (visible === entry.isIntersecting) return
    visible = entry.isIntersecting
    if (visible) play()
    else run++
  }, {threshold: .4}).observe(stage)
}
const centerOf = (stage, element) => {
  const outer = stage.getBoundingClientRect(), r = element.getBoundingClientRect()
  return [r.left - outer.left + r.width / 2, r.top - outer.top + r.height / 2]
}
const pointAt = (stage, target) => {
  const pointer = stage.querySelector('.pointer')
  const [x, y] = centerOf(stage, target)
  pointer.style.transform = `translate(${x}px,${y}px)`
  pointer.removeAttribute('hidden')
}
const markCaption = (stage, current) => {
  const captions = stage.parentElement.querySelectorAll('.gestures li')
  captions.forEach((caption, i) => caption.classList.toggle('current', i === current))
}
const setActive = (stage, ...items) => {
  for (const item of stage.querySelectorAll('.active')) item.classList.remove('active')
  for (const item of items) item.classList.add('active')
}
const iconOf = item => item.querySelector('.px')
// Sends a dot from the edge of one element to the facing edge of another.
const sendDot = (stage, from, to, duration, ...classes) => {
  const a = from.getBoundingClientRect(), b = to.getBoundingClientRect()
  const [ax, ay] = centerOf(stage, from), [bx, by] = centerOf(stage, to)
  const across = a.top < b.bottom && b.top < a.bottom
  const start = across ? [ax + Math.sign(bx - ax) * a.width / 2, ay] : [ax, ay + Math.sign(by - ay) * a.height / 2]
  const end = across ? [bx - Math.sign(bx - ax) * b.width / 2, start[1]] : [ax, by - Math.sign(by - ay) * b.height / 2]
  const dot = document.createElement('i')
  dot.classList.add('dot', ...classes)
  stage.append(dot)
  const frames = [start, end].map(([x, y]) => ({transform: `translate(${x}px,${y}px)`}))
  dot.animate(frames, {duration, fill: 'forwards'}).finished.then(() => dot.remove())
}

// The access board, in 3 scenes: one access changes, Jason leaves, then Amy takes the free line.
{
  const board = document.querySelector('.board')
  const [, jason, sarah] = board.querySelectorAll('.line:not(.heads)')
  const cells = line => [...line.querySelectorAll('.cell')]
  const person = jason.querySelector('b')
  const name = person.querySelector('span')
  const amyAccess = [0, 1, 3].map(i => cells(jason)[i])
  const original = [jason, sarah].flatMap(cells).map(cell => [cell, cell.className])

  for (const line of board.querySelectorAll('.line')) cells(line).forEach((cell, i) => cell.style.setProperty('--i', i))

  const give = cell => { cell.className = 'cell on fresh' }
  const remove = cell => { cell.className = 'cell lost' }
  const clear = cell => { cell.className = 'cell' }
  const reset = () => {
    for (const [cell, state] of original) cell.className = state
    name.textContent = 'Jason'
    person.className = ''
  }
  const mark = current => markCaption(board, current)
  const point = target => pointAt(board, target)

  // Each step: what happens, then how long it stays on screen.
  const steps = [
    [() => { reset(); mark(0); point(cells(sarah)[1]) }, 550],
    [() => give(cells(sarah)[1]), 400],
    [() => point(cells(sarah)[3]), 450],
    [() => remove(cells(sarah)[3]), 1000],

    [() => { mark(1); cells(sarah)[1].className = 'cell on'; clear(cells(sarah)[3]); point(name) }, 550],
    [() => { person.className = 'leaving'; cells(jason).filter(cell => cell.matches('.on')).forEach(remove) }, 900],
    [() => { cells(jason).forEach(clear); person.className = 'leaving walking away' }, 800],

    [() => { mark(2); name.textContent = 'Amy'; person.className = 'walking' }, 600],
    ...amyAccess.flatMap(cell => [
      [() => { person.className = ''; point(cell) }, 450],
      [() => give(cell), 250],
    ]),
    [() => {}, 1200],
  ]
  if (still) {
    give(cells(sarah)[1])
    remove(cells(sarah)[3])
  } else demonstration(board, steps)
}

// One database, in 3 scenes: own rows for Emily then Jason, a hidden column for Sarah, then 1 record opened.
{
  const vault = document.querySelector('.vault')
  const account = vault.querySelector('[data-of=jason] .bank i')
  const viewer = name => vault.querySelector(`[data-name=${name}] .px`)
  const see = name => { vault.dataset.view = name }
  const open = opened => account.classList.toggle('opened', opened)

  if (!still) demonstration(vault, [
    [() => { open(false); markCaption(vault, 0); pointAt(vault, viewer('emily')) }, 450],
    [() => see('emily'), 1700],
    [() => pointAt(vault, viewer('jason')), 450],
    [() => see('jason'), 1700],
    [() => { markCaption(vault, 1); pointAt(vault, viewer('sarah')) }, 450],
    [() => see('sarah'), 2200],
    [() => { markCaption(vault, 2); pointAt(vault, account) }, 550],
    [() => open(true), 2600],
  ])
}

// From isolation to live, in 3 scenes: teams fill the rooms, IT approves 2 apps and refuses 1, then the list names who did what.
{
  const release = document.querySelector('.release')
  const rooms = [...release.querySelectorAll('.room')]
  const gate = release.querySelector('.gate')
  const live = release.querySelector('.live')
  const arrivals = [...live.querySelectorAll('.new')]
  const crossing = 850

  const reset = () => {
    for (const room of rooms) room.className = 'room empty'
    for (const row of arrivals) row.classList.add('waiting')
    live.classList.add('quiet')
  }
  // The app leaves its room, passes through Goverun, then takes its line in the list.
  const ship = (room, row) => {
    const app = room.querySelector('.app'), traveller = app.cloneNode(true)
    const stops = [app, gate, row.querySelector('.app')].map(stop => centerOf(release, stop))
    const half = app.offsetWidth / 2
    traveller.classList.add('traveller')
    release.append(traveller)
    room.className = 'room empty'
    const frames = stops.map(([x, y]) => ({transform: `translate(${x - half}px,${y - half}px)`}))
    traveller.animate(frames, {duration: crossing, easing: 'linear', fill: 'forwards'}).finished.then(() => {
      traveller.remove()
      row.classList.remove('waiting')
    })
  }
  const approve = (room, row) => [
    [() => pointAt(release, room), 450],
    [() => room.classList.add('approved'), 300],
    [() => ship(room, row), crossing + 100],
  ]

  if (!still) demonstration(release, [
    [() => { reset(); markCaption(release, 0); release.querySelector('.pointer').setAttribute('hidden', '') }, 350],
    ...rooms.map(room => [() => room.classList.remove('empty'), 200]),
    [() => {}, 900],

    [() => markCaption(release, 1), 0],
    ...approve(rooms[0], arrivals[0]),
    ...approve(rooms[2], arrivals[1]),
    [() => pointAt(release, rooms[4]), 450],
    [() => rooms[4].classList.add('refused'), 1100],

    [() => { markCaption(release, 2); live.classList.remove('quiet') }, 2800],
  ])
}

// The audit log, in 3 scenes: an entry shows what changed, then who did it and by what right, then a refusal shows the same proof.
{
  const journal = document.querySelector('.journal')
  const entries = [...journal.querySelectorAll('.entries li')]
  const [change, refusal] = journal.querySelectorAll('.proof')
  const [changed, refused] = [entries[2], entries[5]]

  const pick = entry => {
    for (const other of entries) other.classList.toggle('picked', other === entry)
  }
  const hide = proof => { for (const part of proof.children) part.classList.remove('lit') }
  const reset = () => {
    for (const entry of entries) entry.classList.add('waiting')
    pick(null)
    hide(change)
    hide(refusal)
    journal.querySelector('.pointer').setAttribute('hidden', '')
  }
  const choose = entry => [
    [() => pointAt(journal, entry.querySelector('b')), 450],
    [() => pick(entry), 250],
  ]
  const show = (parts, last) => parts.map((part, i) => [() => part.classList.add('lit'), i === parts.length - 1 ? last : 400])

  if (still) {
    hide(refusal)
    pick(changed)
  } else demonstration(journal, [
    [() => { reset(); markCaption(journal, 0) }, 250],
    ...entries.map(entry => [() => entry.classList.remove('waiting'), 130]),
    [() => {}, 300],
    ...choose(changed),
    ...show([change.children[0]], 1700),
    [() => markCaption(journal, 1), 0],
    ...show([...change.children].slice(1), 2000),
    [() => { markCaption(journal, 2); pick(null); hide(change) }, 0],
    ...choose(refused),
    ...show([...refusal.children], 2000),
  ])
}

// High availability: server 1 stops, server 2 takes over, then a write reaches the 2 databases left.
if (!still) {
  const servers = document.querySelector('.servers')
  const [first, second, third] = servers.querySelectorAll('.nodes>li')
  const status = first.querySelector('p span')
  const [goverun, app, database] = second.querySelectorAll('ul li')
  const copy = third.querySelector('ul li')

  demonstration(servers, [
    [() => { first.className = ''; status.textContent = 'In service'; setActive(servers); pointAt(servers, first.querySelector('p')) }, 900],
    [() => { first.className = 'down'; status.textContent = 'Stopped' }, 700],
    [() => setActive(servers, goverun, app), 1500],
    [() => { setActive(servers); sendDot(servers, iconOf(app), iconOf(database), 350) }, 350],
    [() => { setActive(servers, database); sendDot(servers, iconOf(database), iconOf(copy), 700) }, 700],
    [() => setActive(servers, database, copy), 2200],
  ])
}

// Isolation: a dot stops between 2 apps, then every app reaches Goverun.
if (!still) {
  const cells = document.querySelector('.cells')
  const apps = cells.querySelectorAll('span')
  const crosses = cells.querySelectorAll('.tick')
  const goverun = cells.querySelector('b')
  const block = (app, cross) => [
    [() => sendDot(cells, app, cross, 400, 'refused'), 400],
    [() => cross.classList.remove('waiting'), 700],
  ]

  demonstration(cells, [
    [() => { for (const cross of crosses) cross.classList.add('waiting') }, 600],
    ...block(apps[0], crosses[0]),
    ...block(apps[2], crosses[1]),
    ...[1, 2].map(() => [() => { for (const app of apps) sendDot(cells, app, goverun, 600) }, 800]),
    [() => {}, 1000],
  ])
}

// Recovery: the backup is made, the old cluster is lost, then the backup becomes a new cluster.
if (!still) {
  const steps = document.querySelector('.steps')
  const [old, backup, fresh] = steps.children

  demonstration(steps, [
    [() => { setActive(steps); for (const step of steps.children) step.className = 'waiting'; old.className = 'waiting active' }, 700],
    [() => sendDot(steps, iconOf(old), iconOf(backup), 600), 600],
    [() => { backup.className = 'active' }, 700],
    [() => { old.className = 'lost' }, 900],
    [() => sendDot(steps, iconOf(backup), iconOf(fresh), 600), 600],
    [() => { fresh.className = 'active' }, 2200],
  ])
}

// Each standard in turn lights the facts that help with it.
if (!still) {
  const list = document.querySelector('.all')
  const standards = document.querySelector('.standards')
  const facts = [...list.querySelectorAll('[data-helps]')]

  demonstration(list, [...standards.children].map(standard => [() => {
    setActive(standards, standard)
    setActive(list, ...facts.filter(fact => fact.dataset.helps.split(',').includes(standard.textContent)))
  }, 1900]))
}

// The standards scroll in a loop. 5 copies cover a 4K screen.
if (!still) {
  const list = $('band').firstElementChild
  for (let i = 0; i < 4; i++) list.after(list.cloneNode(true))
  for (const copy of [...$('band').children].slice(1)) copy.setAttribute('aria-hidden', 'true')
  $('band').classList.add('moving')
}
