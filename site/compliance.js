// On small screens, each standard opens and closes. Without this script, everything stays open.
const small = matchMedia('(max-width:640px)')
const standards = [...document.querySelectorAll('.norm')].map(norm => {
  const title = norm.querySelector('h3')
  return {title, name: title.textContent, list: norm.querySelector('ul')}
})

const layout = () => {
  standards.forEach(({title, name, list}, i) => {
    title.textContent = small.matches ? '' : name
    list.hidden = small.matches && i > 0
    if (!small.matches) return
    const button = document.createElement('button')
    button.type = 'button'
    button.textContent = name
    button.setAttribute('aria-expanded', String(!list.hidden))
    button.addEventListener('click', () => {
      list.hidden = !list.hidden
      button.setAttribute('aria-expanded', String(!list.hidden))
    })
    title.append(button)
  })
}
small.addEventListener('change', layout)
layout()
