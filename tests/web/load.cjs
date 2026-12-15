// Test fixture only. Provision one-time codes in the local test database.
// Every subject exchanges a code at each app origin through the actual proxy.
const { execFileSync } = require("node:child_process")
const { randomUUID, randomBytes, createHash } = require("node:crypto")
const assert = require("node:assert/strict")
const http = require("node:http")

if (!/^gvr(test|proxy)[a-z0-9_-]*$/.test(process.env.COMPOSE_PROJECT_NAME || "")) {
  throw Error("Run in a dedicated local Compose project named gvrtest…")
}
function sql(input) {
  return execFileSync(
    "docker",
    [
      "compose",
      "exec",
      "-T",
      "-e",
      "PGPASSWORD=local",
      "postgres",
      "psql",
      "-XqAt",
      "-v",
      "ON_ERROR_STOP=1",
      "-h",
      "127.0.0.1",
      "-U",
      "goverun",
      "-d",
      "goverun",
    ],
    { input, encoding: "utf8", stdio: ["pipe", "pipe", "pipe"] },
  ).trim()
}
const batch = randomUUID().slice(0, 8)
const users = Array.from({ length: 200 }, (_, i) => ({
  id: randomUUID(),
  group: i % 4,
  code: {},
  cookie: {},
}))
const traces = []
const agent = new http.Agent({ keepAlive: true, maxSockets: 200, maxFreeSockets: 200 })
const invoke = "app:probe:invoke"
const read = "app:probe:tasks.read.own"
const permissions = [[invoke, read, "app:probe:tasks.create.own"], [invoke, read], [invoke], [invoke]]
const role = (g) => "test_" + batch + "_" + g
function seed() {
  let input = "BEGIN;"
  for (const [group, grants] of permissions.entries())
    input += `INSERT INTO rootcx_system.rbac_roles(name,permissions)
      VALUES('${role(group)}',ARRAY['app:tasks:invoke','app:tasks:tasks.read.own','${grants.join("','")}']);`
  for (const u of users) {
    input += `INSERT INTO rootcx_system.users(id,email) VALUES('${u.id}','${u.id}@load.test');
      INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES('${u.id}','${role(u.group)}');`
    for (const app of ["tasks", "probe"]) {
      const code = (u.code[app] = randomBytes(32).toString("base64url"))
      const hash = createHash("sha256").update(code).digest("hex")
      input += `INSERT INTO ${app}.tasks(owner_id,title,done) VALUES('${u.id}','row-${u.id}',false);
        INSERT INTO pooled.web_sessions(subject,installation,digest,redeem_by,expires)
        SELECT '${u.id}',id,decode('${hash}','hex'),now()+interval '90 seconds',now()+interval '10 minutes'
        FROM rootcx_system.app_installations WHERE active AND app_id='${app}';`
    }
  }
  sql(input + "COMMIT;")
}
function request(u, app, path, method = "GET") {
  const host = app + ".localhost:9101"
  const headers = { host, origin: "http://" + host }
  if (u.cookie[app]) headers.cookie = u.cookie[app]
  return new Promise((resolve, reject) => {
    const start = performance.now()
    const req = http.request(
      { agent, host: "127.0.0.1", port: 9101, path, method, headers, timeout: 30000 },
      (res) => {
        const chunks = []
        res.on("data", (c) => chunks.push(c))
        res.on("error", reject)
        res.on("end", () => {
          try {
            const status = res.statusCode
            if (path === "/.goverun/login") {
              assert.equal(status, 204)
              u.cookie[app] = res.headers["set-cookie"][0].split(";")[0]
            } else {
              const trace = res.headers["x-goverun-trace"]
              assert.match(trace, /^[a-f0-9-]{36}$/)
              traces.push([trace, u.id, status])
            }
            resolve({ status, body: Buffer.concat(chunks).toString(), ms: performance.now() - start })
          } catch (e) {
            reject(e)
          }
        })
      },
    )
    req.on("error", reject).on("timeout", () => req.destroy(Error("Request timed out")))
    req.end(path === "/.goverun/login" ? u.code[app] : null)
  })
}
const seen = new Map()
async function wave(label, app, path, method = "GET", after = false) {
  const responses = await Promise.all(users.map((u) => request(u, app, path, method)))
  let denied = 0
  for (const [index, { status, body }] of responses.entries()) {
    const u = users[index]
    const blocked = app === "probe" && (u.group === 3 || (method === "POST" && u.group !== 0))
    assert.equal(status, blocked ? 403 : 200, `${label} group ${u.group}, HTTP ${status}`)
    if (blocked) {
      denied++
      continue
    }
    if (app === "tasks") {
      const rows = new Set(body.match(/row-[a-f0-9-]{36}/g))
      assert.deepEqual([...rows], ["row-" + u.id])
    } else {
      const { pid, owners } = JSON.parse(body)
      const count = u.group === 2 ? 0 : u.group === 0 && after ? 2 : 1
      assert.deepEqual(owners, Array(count).fill(u.id))
      if (!seen.has(pid)) seen.set(pid, new Set())
      seen.get(pid).add(u.id)
    }
  }
  const times = responses.map((r) => r.ms).sort((a, b) => a - b)
  console.log(
    label,
    "n=200",
    "denied=" + denied,
    "p50=" + Math.round(times[99]) + "ms",
    "p95=" + Math.round(times[189]) + "ms",
  )
}
async function run() {
  seed()
  for (const app of ["probe", "tasks"])
    await Promise.all(users.map((u) => request(u, app, "/.goverun/login", "POST")))
  sql(
    `UPDATE rootcx_system.rbac_roles SET permissions=array_remove(permissions,'${invoke}') WHERE name='${role(3)}';`,
  )
  await wave("Next.js SSR", "tasks", "/")
  await wave("SQLAlchemy read", "probe", "/tasks")
  await wave("SQLAlchemy insert", "probe", "/tasks", "POST", true)
  await wave("SQLAlchemy read after reuse", "probe", "/tasks", "GET", true)
  assert.ok(seen.size > 0 && seen.size <= 8)
  const counts = [...seen.values()].map((s) => s.size)
  assert.ok(Math.max(...counts) > 1)
  await new Promise((resolve) => setTimeout(resolve, 750))
  const check =
    sql(`WITH expected(trace,subject,status) AS (VALUES ${traces.map(([t, u, s]) => `('${t}'::uuid,'${u}'::uuid,${s})`).join(",")})
    SELECT count(*), count(*) FILTER(WHERE a.status=403), count(l.id),
      count(l.id) FILTER(WHERE l.actor_uid=e.subject AND l.new_record->>'owner_id'=e.subject::text)
    FROM expected e JOIN pooled.http_audit a ON a.trace=e.trace AND a.actor=e.subject AND a.status=e.status AND a.finished_at IS NOT NULL
    AND a.outcome IN ('complete','rejected')
    LEFT JOIN rootcx_system.audit_log l ON l.trigger_ref=e.trace::text AND l.table_schema='probe';`)
  console.log("Postgres PIDs", seen.size, "distinct subjects per PID", counts.join(","))
  console.log("Reconciled requests | denials | writes | matching actor and owner", check)
  assert.equal(check, "800|250|50|50")
}
run()
  .catch((e) => {
    console.error(e.stderr?.slice(-500) || e.message)
    process.exitCode = 1
  })
  .finally(() => agent.destroy())
