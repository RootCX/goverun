// Local browser qualification. The CLI supplies single-use launch URLs over stdin.
const { chromium } = require("playwright-core")
const assert = require("node:assert/strict")
const input = JSON.parse(require("node:fs").readFileSync(0, "utf8"))
async function verify(browser, actor, index) {
  const page = await browser.newPage()
  const origin = new URL(actor.link).origin
  page.setDefaultTimeout(18000)
  await page.goto(actor.link)
  await page.waitForURL(origin + "/")
  await page.getByRole("heading", { name: "Release checklist" }).waitFor()
  await page.getByText(actor.email, {exact: true}).waitFor()
  const cookie = (await page.context().cookies()).find(c => c.name === "__Host-goverun")
  assert.ok(cookie.httpOnly && cookie.sameSite === "Strict" && cookie.secure && cookie.domain === new URL(origin).hostname)
  const replay = await page.evaluate(async code => (await fetch("/.goverun/login", {method:"POST",body:code})).status,
    actor.link.split("#")[1])
  assert.equal(replay,401)
  const title = "approval-" + input.id + "-" + index
  await page.getByRole("textbox").fill(title)
  await page.getByRole("button", {name:"Add task"}).click()
  const box = page.getByRole("checkbox", { name:title })
  await box.click()
  await page.getByRole("checkbox", { name:title, checked:true }).waitFor()
  return {page,title}
}
async function run(){
  const browser = await chromium.launch({headless:true, args:[
    "--host-resolver-rules=MAP *.apps.test 127.0.0.1:" + input.port,
    "--no-proxy-server", "--ignore-certificate-errors-spki-list=" + input.pins.join(",")
  ]})
  try {
    const people = await Promise.all(input.actors.map((u,i) => verify(browser,u,i)))
    for (const {page,title} of people) {
      const response = await page.reload()
      assert.equal(response.status(),200)
      const html = await response.text()
      for(const row of people) assert.equal(html.includes(row.title),row.title===title)
      assert.equal((await page.evaluate(async ()=>(await fetch("/.goverun/logout",{method:"POST"})).status)),204)
      assert.equal((await page.reload()).status(),401)
    }
  } finally {await browser.close()}
}
run().catch(e=>{ console.error(e.message.replace(/#[A-Za-z0-9_-]+/g,"#redacted"));process.exitCode=1 })
