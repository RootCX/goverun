const assert = require("node:assert/strict")
const { chromium } = require("playwright-core")
const { readFileSync } = require("node:fs")

async function explore(browser, link) {
  const page = await browser.newPage({ viewport: { width: 1360, height: 900 } })
  page.setDefaultTimeout(7500)
  const errors = []
  page.on("pageerror", (e) => errors.push(e.message))
  const { origin, hash } = new URL(link)
  const play = (body, extra = {}) =>
    fetch(origin + "/play", {
      method: "POST",
      headers: { origin, "content-type": "application/json", "x-playground": hash.slice(1), ...extra },
      body: JSON.stringify(body),
    })
  const view = { user: "lea", action: "view" }
  assert.equal((await play(view, { origin: "https://unrelated.test" })).status, 403)
  assert.equal((await play(view, { "x-playground": "" })).status, 403)
  assert.equal((await play({ ...view, user: "operator" })).status, 400)
  assert.equal((await play({ ...view, action: "grant", target: "paul", mode: "approve" })).status, 400)
  assert.equal((await play({ ...view, action: "sql", query: "SELECT 1" })).status, 400)
  assert.equal((await fetch(origin + "/api/expenses")).status, 404)
  const click = (name) => page.getByRole("button", { name, exact: true }).click()
  const title = (text) => page.getByRole("heading", { name: text }).waitFor()
  const shot = async (name) => {
    if (process.env.PLAYGROUND_SCREENSHOTS)
      await page.screenshot({
        path: process.env.PLAYGROUND_SCREENSHOTS + "/" + name + ".png",
        fullPage: true,
        animations: "disabled",
      })
  }
  async function act(operation) {
    const [response] = await Promise.all([page.waitForResponse((r) => r.url() === origin + "/play"), operation()])
    assert.equal(response.status(), 200)
    const body = await response.text()
    assert.doesNotMatch(body, /accessToken|refreshToken|x-goverun-ticket|postgres:\/\/|set-cookie|operator@/i)
    await page.locator('main[aria-busy="false"]').waitFor()
    return JSON.parse(body)
  }
  const submit = () => act(() => click("Submit expense"))
  const role = (mode) => act(() => page.getByLabel("Paul access").selectOption(mode))
  const toggle = () => act(() => page.getByRole("switch").click())
  const agent = (name) => act(() => click("Ask as " + name))
  const rows = (state) => state.data.rows.map((row) => [row.title, Number(row.cents)])
  await page.goto(link)
  await title("Submit Léa’s first expense")
  assert.equal(page.url(), origin + "/")
  await shot("welcome")
  const lea = await submit()
  assert.deepEqual(rows(lea), [["Train ticket", 4200]])
  assert.equal(lea.events.find((e) => e.trace === lea.result.trace)?.record, lea.data.rows[0].id)
  const paul = await act(() => click("Paul"))
  assert.deepEqual(rows(paul), [])
  assert.equal(await page.getByText("Train ticket", { exact: true }).count(), 0)
  const denied = await submit()
  assert.equal(denied.result.status, 403)
  assert.equal(denied.result.code, "42501")
  assert.deepEqual(rows(denied), [])
  assert.equal(denied.events.find((e) => e.trace === denied.result.trace)?.result, "403")
  await title("Give Paul the Editor role")
  await shot("denied")
  await role("editor")
  const allowed = await submit()
  assert.deepEqual(rows(allowed), [["Taxi", 1550]])
  assert.equal(allowed.events.find((e) => e.trace === allowed.result.trace)?.record, allowed.data.rows[0].id)
  const { comparison } = await act(() => click("Compare SQL results"))
  assert.equal(comparison.lea.query, comparison.paul.query)
  assert.doesNotMatch(comparison.lea.query, /where/i)
  assert.deepEqual(comparison.lea.rows, lea.data.rows)
  assert.deepEqual(comparison.paul.rows, allowed.data.rows)
  await title("Can Paul approve his own expense?")
  await shot("compare")
  assert.equal((await agent("Paul")).result, "denied")
  await title("Turn off agent approvals")
  await toggle()
  assert.equal((await agent("Sarah")).result, "denied")
  await title("Restore the agent’s permission")
  await toggle()
  const approved = await agent("Sarah")
  assert.equal(approved.result, "approved")
  assert.deepEqual(approved.data.approved, [allowed.data.rows[0].id])
  const calls = approved.events.filter((e) => e.action === "approve")
  assert.deepEqual(
    calls.map((e) => [e.actor, e.result, !!e.record]),
    [
      ["sarah", "approved", true],
      ["sarah", "denied", false],
      ["paul", "denied", false],
    ],
  )
  await page.locator("summary").filter({ hasText: "Approved" }).first().click()
  await page.getByText(/INSERT expenses.approvals/).waitFor()
  await shot("approved")
  assert.equal((await role("none")).data.status, 403)
  await title("Access revoked")
  const resumed = await role("editor")
  assert.deepEqual(rows(resumed), rows(allowed))
  assert.deepEqual(rows(await act(() => click("Léa"))), rows(lea))
  await page.reload()
  await title("Switch to Paul")
  await click("Use your own app")
  for (const command of ["npx goverun init my-app", "npx goverun deploy"])
    await page.getByText(command, { exact: true }).waitFor()
  await click("Close")
  for (const width of [320, 390, 768, 1024, 1440]) {
    await page.setViewportSize({ width, height: 840 })
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),
      true,
      "overflow at " + width,
    )
  }
  assert.deepEqual(errors, [])
  // Prove backend reuse rather than assuming it from a successful first request.
  const seen = new Map()
  let shared
  for (let i = 0; i < 20; i++) {
    const user = i % 2 ? "paul" : "lea"
    const state = await (await play({ ...view, user })).json()
    assert.deepEqual(rows(state), rows(user === "lea" ? lea : allowed))
    const pid = state.data.pid
    assert.ok(pid)
    if (seen.has(pid) && seen.get(pid) !== user) shared = pid
    seen.set(pid, user)
  }
  assert.ok(shared, "No PostgreSQL backend served both users")
  console.log(
    "PASS playground · private entry, 42501, role change, RLS on shared backend",
    shared,
    "· two delegated denials, approval, audit, revocation, mobile",
  )
}

async function main() {
  const link = readFileSync(0, "utf8").match(/http:\/\/127\.0\.0\.1:\d+\/#\w{64}/)?.[0]
  assert.ok(link, "Missing playground link")
  const browser = await chromium.launch()
  try {
    await explore(browser, link)
  } finally {
    await browser.close()
  }
}
main().catch((e) => {
  console.error(e)
  process.exitCode = 1
})
