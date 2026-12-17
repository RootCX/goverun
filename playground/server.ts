import { access, activity, delegate, expense, grant, setup } from "./core"

const key = process.env.PLAY_KEY!
if (!/^[\da-f]{64}$/.test(key)) throw new Error("Missing playground key.")
await setup()
// Verify the live ingress and SQL path before the CLI opens the browser.
await expense("lea")

const reject = (status: number) => new Response(null, { status })
const headers = {
  "Cache-Control": "no-store",
  "X-Content-Type-Options": "nosniff",
  "Referrer-Policy": "no-referrer",
  "Content-Security-Policy":
    "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
}

async function run(input: any) {
  const { action, user, mode, target, report } = input
  if (user !== "lea" && user !== "paul") return reject(400)
  let result, comparison
  if (action === "grant") {
    if (
      !(["lea", "paul"].includes(target) && ["editor", "viewer", "none"].includes(mode)) &&
      !(target === "agent" && ["approve", "disabled"].includes(mode))
    )
      return reject(400)
    await grant(target, mode)
  } else if (action === "submit") {
    if (
      typeof input.title !== "string" ||
      !input.title.trim() ||
      input.title.length > 64 ||
      !Number.isSafeInteger(input.cents) ||
      input.cents < 1 ||
      input.cents > 9999999
    )
      return reject(400)
    result = await expense(user, { title: input.title, cents: input.cents })
  } else if (action === "compare") {
    comparison = { lea: await expense("lea"), paul: await expense("paul") }
  } else if (action === "delegate") {
    if (user !== "paul" || !["paul", "sarah"].includes(target) || typeof report !== "string") return reject(400)
    result = await delegate(target, report)
  } else if (action !== "view") return reject(400)
  const data = comparison?.[user] ?? (result?.rows ? result : await expense(user))
  return Response.json(
    { data, result, comparison, access: await access(), events: await activity(result?.trace ?? data.trace) },
    { headers },
  )
}

Bun.serve({
  port: 8080,
  maxRequestBodySize: 2048,
  idleTimeout: 45,
  async fetch(req) {
    const { pathname } = new URL(req.url)
    const host = req.headers.get("host") ?? ""
    if (!/^127\.0\.0\.1:\d+$/.test(host)) return reject(403)
    if (req.method === "GET" && pathname === "/ready") return new Response("OK")
    if (req.method === "GET" && (pathname === "/" || /^\/_next\/static\/[\w./-]+$/.test(pathname))) {
      // Only public Next.js assets travel directly. All expense requests use Core ingress.
      const res = await fetch("http://web-expenses:8080" + pathname, { redirect: "error" })
      return new Response(res.body, {
        status: res.status,
        headers: { ...headers, "Content-Type": res.headers.get("content-type")! },
      })
    }
    if (pathname !== "/play" || req.method !== "POST") return reject(404)
    if (
      req.headers.get("origin") !== "http://" + host ||
      req.headers.get("x-playground") !== key ||
      req.headers.get("content-type") !== "application/json"
    )
      return reject(403)
    const body = await req.json().catch(() => null)
    if (!body) return reject(400)
    return run(body)
  },
  error(error) {
    console.error(error.message)
    return reject(502)
  },
})
