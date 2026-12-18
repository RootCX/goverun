const { chromium } = require("playwright-core")
const { execFileSync } = require("node:child_process")
const assert = require("node:assert/strict")
const cli = (...args) =>
  execFileSync(process.env.GOVERUN_CLI || "./goverun", args, { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] })
const url = "http://tasks.localhost:9101/"
async function open(browser, user) {
  const page = await browser.newPage()
  page.setDefaultTimeout(9000)
  page.on("pageerror", (e) => console.error("Page error", e.message.slice(0, 120)))
  page.on("response", (r) => {
    if (r.status() >= 400 || r.request().method() === "POST")
      console.log(r.request().method(), new URL(r.url()).pathname, r.status())
  })
  const link = cli("login", "tasks", user).match(/http:\/\/tasks\.localhost:9101\/\.goverun\/login#[\w-]+/)[0]
  await page.goto(link)
  await page.waitForURL(url)
  await page.getByRole("heading", { name: "Release checklist" }).waitFor()
  await page.getByText(user + "@tasks.test").waitFor()
  const session = (await page.context().cookies()).find((c) => c.name === "goverun")
  assert.ok(session.httpOnly && session.sameSite === "Strict")
  const result = await page.evaluate(
    async (code) => (await fetch("/.goverun/login", { method: "POST", body: code })).status,
    link.split("#")[1],
  )
  assert.equal(result, 401)
  return page
}
async function add(page, title) {
  await page.getByRole("textbox").fill(title)
  await page.getByRole("button", { name: "Add task" }).click()
}
async function run(browser) {
  const title = "Ship release " + Date.now()
  assert.equal((await fetch("http://127.0.0.1:9101/", { headers: { host: "invalid" } })).status, 421)
  cli("access", "tasks", "editor")
  const page = await open(browser, "dev")
  await add(page, title)
  await page.getByText(title, { exact: true }).waitFor()
  const ssr = await page.reload()
  assert.ok((await ssr.text()).includes(title))
  console.log("SSR and Server Action insert passed")
  cli("access", "tasks", "viewer")
  await add(page, "Forbidden " + title)
  await page.getByRole("alert").filter({ hasText: "Permission denied" }).waitFor()
  cli("access", "tasks", "editor")
  const box = page.getByRole("checkbox", { name: title })
  await box.click()
  await page.getByRole("checkbox", { name: title, checked: true }).waitFor()
  await page.reload()
  assert.equal(await box.getAttribute("aria-checked"), "true")
  cli("access", "tasks", "editor", "sam")
  const sam = await open(browser, "sam")
  assert.equal(await sam.getByText(title, { exact: true }).count(), 0)
  await add(sam, "Sam " + title)
  await sam.getByText("Sam " + title, { exact: true }).waitFor()
  await page.reload()
  assert.equal(await page.getByText("Sam " + title, { exact: true }).count(), 0)
  cli("access", "tasks", "none", "sam")
  assert.equal((await sam.reload()).status(), 403)
  assert.match(cli("audit","tasks","--user","sam","--denied"), /Denied by Goverun/)
  const changes = JSON.parse(cli("audit","tasks","--changes","--json"))
  assert.ok(changes.some(e => e.details.table === "tasks" && e.action === "UPDATE"))
  assert.ok(!JSON.stringify(changes).includes(title))
  const audit = cli("audit", "tasks", "--raw")
  assert.ok(audit.includes("INSERT tasks.tasks") && audit.includes("UPDATE tasks.tasks"))
  assert.ok(!audit.includes("Forbidden " + title))
  console.log("Role change, update, independent sessions, revocation and SQL audit passed")
  console.log(
    audit
      .split("\n")
      .filter((l) => l.includes(title))
      .join("\n"),
  )
}
;(async () => {
  const browser = await chromium.launch({ headless: true })
  try {
    await run(browser)
  } finally {
    await browser.close()
  }
})().catch((err) => {
  console.error(err.message.replace(/#[\w-]{43}/g, "#redacted"))
  process.exitCode = 1
})
