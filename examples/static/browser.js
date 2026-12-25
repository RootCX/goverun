// Static Core application. The browser only talks to its own origin.
const form = document.querySelector("form")
const title = form.querySelector("input")
const list = document.querySelector("ul")
const status = document.querySelector("[role=status]")
const alert = document.querySelector("[role=alert]")
let ready = false, busy = true

async function request(data) {
  const response = await fetch("/tasks", {
    method: data ? "POST" : "GET",
    headers: data ? { "Content-Type": "application/json" } : {},
    body: JSON.stringify(data), mode: "same-origin", redirect: "error", cache: "no-store"
  })
  if (response.status === 401) throw new Error("Open a new sign-in link for this app.")
  if (response.status === 403) throw new Error("Permission denied. Your role doesn’t allow this action.")
  if (response.status === 404) throw new Error("This task no longer exists or you don’t have permission to change it.")
  if (!response.ok) throw new Error("Couldn’t complete the request. Refresh and try again.")
  return response.json()
}

function row(task) {
  const item = document.createElement("li")
  const label = document.createElement("label")
  const box = document.createElement("input")
  const text = document.createElement("span")
  box.type = "checkbox"
  box.checked = task.done
  text.textContent = task.title
  label.append(box, text)
  item.append(label)
  box.addEventListener("change", () => change(async () => {
    try {
      const updated = await request({ id: task.id, done: box.checked })
      task.done = updated.done
    } finally {
      box.checked = task.done
    }
  }))
  return item
}

function controls() {
  title.disabled = busy || !ready
  form.querySelector("button").disabled = title.disabled || !title.value.trim()
  for (const box of list.querySelectorAll("input")) box.disabled = busy
  document.querySelector("output").textContent = list.querySelectorAll("input:not(:checked)").length + " open"
}

async function change(action) {
  busy = true
  alert.hidden = true
  controls()
  try {
    await action()
  } catch (error) {
    alert.textContent = error.message
    alert.hidden = false
  } finally {
    busy = false
    controls()
  }
}

title.addEventListener("input", controls)
form.addEventListener("submit", event => {
  event.preventDefault()
  if (busy || !ready || !title.value.trim()) return
  change(async () => {
    const created = await request({ title: title.value.trim() })
    list.prepend(row(created))
    title.value = ""
  })
})

change(async () => {
  const { email, rows } = await request()
  document.querySelector("small").textContent = email
  list.replaceChildren(...rows.map(row))
  status.textContent = "No tasks yet"
  ready = true
})
