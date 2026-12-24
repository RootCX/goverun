// Runs in the browser. The server renders the initial list and checks each change.
const form = document.querySelector("form")
const title = form.querySelector("input")
const add = form.querySelector("button")
const list = document.querySelector("ul")
const error = document.querySelector("[role=alert]")
const count = document.querySelector("output")
let busy = false

function refresh() {
  count.textContent = list.querySelectorAll("input:not(:checked)").length + " open"
  title.disabled = busy
  add.disabled = busy || !title.value.trim()
  for (const box of list.querySelectorAll("input")) box.disabled = busy
}

async function save(input, box) {
  if (busy) return
  busy = true
  error.hidden = true
  refresh()
  try {
    const response = await fetch("/tasks", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(input)
    })
    if (!response.ok) {
      if (response.status === 403) throw new Error("Permission denied. Your role doesn’t allow this action.")
      if (response.status === 404) throw new Error("Task missing or access denied.")
      if (response.status === 401) throw new Error("Session unavailable. Sign in again.")
      throw new Error("Couldn’t save the task. Refresh and try again.")
    }
    const task = await response.json()
    if (!box) {
      const row = document.createElement("li")
      const label = document.createElement("label")
      box = document.createElement("input")
      box.type = "checkbox"
      box.value = task.id
      label.append(box, document.createElement("span"))
      row.append(label)
      list.prepend(row)
      title.value = ""
    }
    box.nextElementSibling.textContent = task.title
    box.checked = task.done
    box.setAttribute("aria-checked", String(task.done))
  } catch (reason) {
    if (box) box.checked = box.getAttribute("aria-checked") === "true"
    error.textContent = reason instanceof TypeError ? "Session unavailable. Sign in again." : reason.message
    error.hidden = false
  } finally {
    busy = false
    refresh()
    if ("title" in input) title.focus()
    else box.focus()
  }
}

title.addEventListener("input", refresh)
form.addEventListener("submit", event => {
  event.preventDefault()
  if (title.value.trim()) save({ title: title.value })
})
list.addEventListener("change", event => {
  const box = event.target
  if (box.type === "checkbox") save({ id: box.value, done: box.checked }, box)
})
refresh()
