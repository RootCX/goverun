const { chromium } = require("playwright-core")
const { execFileSync } = require("node:child_process")
const http = require("node:http")
const assert = require("node:assert/strict")
const cli = (...args) =>
  execFileSync(process.env.GOVERUN_CLI || "./goverun", args, { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] })
const host = "probe.localhost:9101"
const origin = "http://" + host
function request(path, headers = {}, method = "GET") {
  return new Promise((resolve, reject) => {
    http
      .request(
        { host: "127.0.0.1", port: 9101, method, path, headers: { Host: host, ...headers } },
        (res) => {
          const chunks = []
          res.on("data", (chunk) => chunks.push(chunk))
          res.on("end", () =>
            resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks).toString() }),
          )
        },
      )
      .on("error", reject)
      .end()
  })
}
async function run(browser) {
  assert.equal((await request("/")).status, 401)
  cli("access", "probe", "editor")
  const link = cli("login", "probe").match(/http:\/\/probe\.localhost:9101\/\.goverun\/login#[\w-]+/)[0]
  const page = await browser.newPage()
  page.setDefaultTimeout(7500)
  await page.goto(link)
  await page.waitForURL(origin + "/")
  const session = (await page.context().cookies()).find((c) => c.name === "goverun")
  const Cookie = "goverun=" + session.value
  const get = await request("/?value=hello%20world", {
    Cookie: Cookie + "; theme=dark",
    "X-Goverun-Email": "untrusted",
    Authorization: "Bearer ignored",
    "X-Forwarded-Host": "invalid",
    "X-Rootcx-Ticket": "ignored",
  })
  const echo = JSON.parse(get.body)
  assert.deepEqual(echo, {
    user: "dev@probe.test",
    host,
    cookies: ["theme"],
    authorization: false,
    query: "hello world",
    trace: get.headers["x-goverun-trace"],
  })
  assert.deepEqual(get.headers["set-cookie"], ["theme=light; Path=/"])
  assert.equal(get.headers["cache-control"], "private, no-store")
  assert.equal((await request("/", { Cookie, Host: "tasks.localhost:9101" })).status, 401)
  assert.equal(
    (await request("/file", { Cookie, Origin: "http://tasks.localhost:9101" }, "POST")).status,
    403,
  )
  assert.equal((await request("/file", { Cookie }, "POST")).status, 403)
  assert.equal((await request("/redirect", { Cookie })).headers.location, "/?value=ok")
  console.log("App isolation, header filtering, private cache, CSRF, redirects and host cookies passed")
  const transport = await page.evaluate(async () => {
    const bytes = new Uint8Array(1024 * 1024 + 57)
    for (let i = 0; i < bytes.length; i++) bytes[i] = i % 251
    const form = new FormData()
    form.set("file", new Blob([bytes]), "binary.bin")
    for (const body of [bytes, form]) {
      const res = await fetch("/file", { method: "POST", body })
      const got = new Uint8Array(await res.arrayBuffer())
      if (!res.ok || got.length !== bytes.length || got.some((v, i) => v !== bytes[i]))
        throw Error("file " + res.status)
    }
    const start = performance.now()
    const reader = (await fetch("/stream")).body.getReader()
    const first = await reader.read()
    const ms = Math.round(performance.now() - start)
    window.stopped = (async () => {
      try {
        while (!(await reader.read()).done) {}
      } catch {}
      return Date.now()
    })()
    const ws = new WebSocket("ws://" + location.host + "/ws")
    window.closedAt = new Promise((resolve) => (ws.onclose = () => resolve(Date.now())))
    const reply = await new Promise((resolve, reject) => {
      ws.onopen = () => ws.send("hello")
      ws.onmessage = (e) => resolve(e.data)
      ws.onerror = () => reject(Error("socket failed"))
      setTimeout(() => reject(Error("socket timeout")), 5000)
    })
    return { ms, reply, first: new TextDecoder().decode(first.value) }
  })
  assert.equal(transport.reply, "hello")
  assert.match(transport.first, /data: 0/)
  assert.ok(transport.ms < 3000)
  console.log(
    "Binary and multipart round trips passed. SSE first chunk",
    transport.ms,
    "ms. WebSocket echo passed.",
  )
  const start = Date.now()
  cli("access", "probe", "none")
  const ended = await page.evaluate(() =>
    Promise.race([
      Promise.all([window.closedAt, window.stopped]),
      new Promise((_, no) => setTimeout(() => no(Error("streams still open")), 5000)),
    ]),
  )
  assert.equal((await request("/", { Cookie })).status, 403)
  console.log(
    "Streams closed after revocation including CLI startup",
    ended.map((t) => t - start),
    "ms",
  )
  cli("access", "probe", "editor")
  assert.equal((await request("/.goverun/logout", { Cookie, Origin: origin }, "POST")).status, 204)
  assert.equal((await request("/", { Cookie })).status, 401)
  console.log("Logout and session invalidation passed")
}
;(async () => {
  const browser = await chromium.launch()
  try {
    await run(browser)
  } finally {
    await browser.close()
  }
})().catch((err) => {
  console.error(err.message.replace(/#[\w-]{43}/g, "#redacted"))
  process.exitCode = 1
})
