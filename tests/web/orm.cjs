// Run against the disposable packaged CLI deployment of examples/orm-expenses.
const { chromium } = require("playwright-core")
const { execFileSync } = require("node:child_process")
const assert = require("node:assert/strict")
const { randomUUID } = require("node:crypto")

if (!process.env.GOVERUN_HOME || !/^g(vrtest|dsi)[a-z0-9_-]+$/.test(process.env.GOVERUN_PROJECT || "")) throw Error("Use a private Compose test deployment")
const cli = (...args) => execFileSync("goverun", args, { encoding: "utf8", timeout: 90000 })
const app = "claims"
const origin = "http://claims.localhost:9101"
const actor = async (browser, name) => {
  cli("access", app, "editor", name)
  const link = cli("login", app, name).trim().split("\n").pop()
  assert.ok(link.startsWith(origin + "/.goverun/login#"))
  const context = await browser.newContext()
  const page = await context.newPage()
  await page.goto(link)
  await page.waitForURL(origin + "/")
  assert.equal(await page.evaluate(() => localStorage.length + sessionStorage.length), 0)
  const session = (await context.cookies()).find(c => c.name === "goverun")
  assert(session?.httpOnly && session.sameSite === "Strict")
  return async (data, expected = 200) => {
    const [status, reply] = await page.evaluate(async (data) => {
      const r = await fetch("/", {method:"POST", headers:{"content-type":"application/json"}, body:JSON.stringify(data)})
      return [r.status, await r.text()]
    }, data)
    assert.equal(status, expected, reply.slice(0,200))
    return status === 200 && JSON.parse(reply)
  }
}

async function main() {
  const browser = await chromium.launch({headless:true})
  const run = randomUUID().slice(0,8)
  try {
    const lea = await actor(browser,"lea"+run)
    const paul = await actor(browser,"paul"+run)
    const a = await lea({op:"create",title:"train"})
    const b = await paul({op:"create",title:"taxi"})
    assert.notEqual(a.id,b.id)
    assert.deepEqual(await lea({op:"rename",id:b.id,title:"wrong"}),{changed:0})
    assert.deepEqual(await lea({op:"rename",id:a.id,title:"TGV"}),{changed:1})
    for (let n=0;n<40;n++) {
      const result = await Promise.all([lea({op:"list"}),paul({op:"list"})])
      assert.deepEqual(result,[{rows:["TGV"]},{rows:["taxi"]}])
    }
    cli("access",app,"viewer","paul"+run)
    assert.deepEqual(await paul({op:"rename",id:b.id,title:"wrong"}),{changed:0})
    await paul({op:"create",title:"wrong"},403)
    cli("access",app,"none","paul"+run)
    await paul({op:"list"},403)
    const changes = JSON.parse(cli("audit",app,"--changes","--json"))
    for (const record of [a.id,b.id]) assert.ok(changes.some(e => e.details.record_id === record))
    const log = cli("audit",app,"--raw")
    assert(log.includes("Schema") && log.includes(a.id) && log.includes(b.id))
    assert(!log.includes("internal_note") && !log.includes("wrong"))
    console.log(JSON.stringify({orm:"SQLAlchemy",browsers:2,concurrentReadPairs:40,
      sessionCookieHttpOnly:true,browserStorageEntries:0,ownUpdate:1,foreignUpdate:0,viewerCreate:403,revoked:403,commitsAudited:3}))
  } finally { await browser.close() }
}
main().catch(e=>{console.error(e.message);process.exitCode=1})
