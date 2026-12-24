// The demo request, in a window over the page. goverun.com/#demo opens it directly.
{
  const $ = id => document.getElementById(`demo-${id}`)
  const dialog = document.getElementById('demo')
  const form = $('form')
  const button = form.querySelector('.button')
  const fields = ['name', 'email', 'company'].map($)
  const missing = {name: 'Enter your name.', email: 'Enter your work email.', company: 'Enter your company.'}
  const intro = [$('title').textContent, $('lead').textContent]

  // Our own messages, in the language of the page. Without JavaScript the browser checks the fields.
  form.noValidate = true

  const wrongWith = field => {
    const value = field.value.trim()
    if (!value) return missing[field.name]
    if (field.name === 'email' && !/^[^\s@<>,;"]+@[^\s@<>,;"]+\.[^\s@<>,;"]+$/.test(value)) return 'Enter a full email, like amy@acme.com.'
    return ''
  }

  const check = field => {
    const wrong = wrongWith(field)
    $(`${field.name}-wrong`).textContent = wrong
    field.setAttribute('aria-invalid', String(Boolean(wrong)))
    return !wrong
  }

  const sending = on => {
    form.classList.toggle('sending', on)
    button.setAttribute('aria-disabled', String(on))
    $('action').textContent = on ? 'Sending' : 'Get a demo'
  }

  const explain = () => {
    if (!navigator.onLine) {
      $('problem').textContent = 'You are offline. Reconnect and try again.'
      return
    }
    const address = document.createElement('a')
    address.href = 'mailto:contact@goverun.com'
    address.textContent = 'contact@goverun.com'
    $('problem').replaceChildren('Something went wrong on our side. Try again, or write to ', address, '.')
  }

  const show = (thanks, [title, lead]) => {
    $('title').textContent = title
    $('lead').textContent = lead
    form.hidden = thanks
    $('guest').hidden = !thanks
  }

  const open = () => {
    dialog.showModal()
    fields[0].focus()
  }

  for (const link of document.querySelectorAll('a[href="#demo"]')) {
    link.addEventListener('click', event => {
      event.preventDefault()
      open()
    })
  }
  if (location.hash === '#demo') open()

  $('close').addEventListener('click', () => dialog.close())
  // A click that starts and ends outside the window closes it. Selecting text does not.
  let outside = false
  dialog.addEventListener('pointerdown', event => { outside = event.target === dialog })
  dialog.addEventListener('click', event => { if (outside && event.target === dialog) dialog.close() })
  // After a request was sent, the next visit starts from an empty form. Unsent text stays.
  dialog.addEventListener('close', () => {
    if (!form.hidden) return
    form.reset()
    show(false, intro)
  })

  for (const field of fields) {
    // Leaving a field empty is not a mistake yet. A half-typed email is.
    field.addEventListener('blur', () => { if (field.value.trim()) check(field) })
    field.addEventListener('input', () => { if (field.getAttribute('aria-invalid') === 'true') check(field) })
  }

  form.addEventListener('submit', async event => {
    event.preventDefault()
    if (form.classList.contains('sending')) return
    $('problem').textContent = ''
    const wrong = fields.filter(field => !check(field))
    if (wrong.length) return wrong[0].focus()
    sending(true)
    try {
      const answer = await fetch(form.action, {method: 'POST', body: new URLSearchParams(new FormData(form)), signal: AbortSignal.timeout(15000)})
      if (!answer.ok) throw new Error(answer.status)
      show(true, [`Thank you, ${$('name').value.trim().split(/\s+/)[0]}`, `We’ll email ${$('email').value.trim()} to set up the demo.`])
      $('title').focus()
    } catch {
      explain()
    }
    sending(false)
  })
}
