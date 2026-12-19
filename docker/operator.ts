import { SQL } from "bun"
import { createHash, randomBytes } from "node:crypto"
import { parseContract, permissions, provision, webAudit, type Contract, type Entity, type Mode, type Tables } from "./web"

const web = process.env.GOVERUN_WEB === "1"
let entities = ["tasks"]
const origin = "http://127.0.0.1:" + (process.env.GOVERUN_CORE_PORT || "9100")
const [command, app, ...args] = process.argv.slice(2)
const action = command === "import" ? "deploy" : command
const signed = process.env.GOVERUN_SIGNED === "1"
let body: Uint8Array | undefined
const user = (action === "access" ? args[1] : args[0]) ?? "dev"
const role = `local:${app}:${user}`
const email = `${user}@${app}.test`
const mapping = action === "link-user" || action === "unlink-user"

let token = ""
async function api<T>(path: string, data?: object, method = data ? "POST" : "GET"): Promise<T> {
  const headers = new Headers()
  if (token) headers.set("Authorization", `Bearer ${token}`)
  if (data && !(data instanceof FormData)) headers.set("Content-Type", "application/json")
  const response = await fetch(`http://core:9100/api/v1${path}`, {
    method,
    headers,
    body: data instanceof FormData || data instanceof Uint8Array ? data : JSON.stringify(data),
  })
  if (!response.ok) {
    const detail = await response.json().catch(() => ({}))
    throw new Error(`${path} returned HTTP ${response.status}. ${detail.error ?? ""}`)
  }
  return response.json() as Promise<T>
}

// Only the local operator can bootstrap an admin. No app or browser receives this session.
async function authenticate() {
  const url = process.env.LOCAL_DATABASE_URL
  if (!url || new URL(url).hostname !== "postgres") throw new Error("Run the local Compose operator.")
  const db = new SQL(url)
  const secret = randomBytes(32).toString("base64url")
  const hash = createHash("sha256").update(secret).digest("hex")
  try {
    await db`
      INSERT INTO rootcx_system.magic_link_tokens (token_hash, email, roles, created_by, expires_at)
      VALUES (decode(${hash}, 'hex'), 'operator@example.invalid', ARRAY['admin'],
              '00000000-0000-0000-0000-000000000001', now() + interval '1 minute')
    `
  } finally {
    await db.close()
  }
  return api<{ accessToken: string; refreshToken: string }>("/auth/magic-link/consume", { token: secret })
}

async function localPolicy(): Promise<{ plan: string; tables: Tables } | undefined> {
  const db = new SQL(process.env.LOCAL_DATABASE_URL!)
  try {
    const [active] = await db`SELECT r.plan, r.contract->'tables' AS tables
      FROM rootcx_system.orm_contracts c JOIN rootcx_system.orm_revisions r ON r.id=c.revision
      WHERE c.app_id=${app} AND c.enabled AND r.digest='local'`
    return active
  } finally { await db.close() }
}

async function changeAccess(mode: Mode, exists: boolean) {
  const policy = web && mode !== "none" ? await localPolicy() : undefined
  const keys = permissions(app, entities, mode, policy?.tables)
  if (web && mode !== "none") keys.push(`app:${app}:invoke`)
  if (exists) await api(`/roles/${encodeURIComponent(role)}`, { permissions: keys }, "PATCH")
  else await api("/roles", { name: role, permissions: keys })
  console.log(`${email} · ${mode}`)
}

async function invitation() {
  return api<{ magicLinkUrl: string }>("/auth/magic-link/generate", {
    email,
    roles: [role],
    tokenDelivery: "nonce",
    expiresInSeconds: 600,
    redirectUri: `${origin}/apps/${app}/`,
  })
}

async function testSession() {
  const link = await invitation()
  return api<{ accessToken: string; refreshToken: string; user: { id: string } }>("/auth/magic-link/consume", {
    token: new URL(link.magicLinkUrl).searchParams.get("token"),
  })
}

async function changeIdentity(enabled: boolean, customerId = args[1], operation = action === "link-user" ? "link" : "unlink") {
  const policy = await localPolicy()
  if (!policy || !Object.values(policy.tables).some(t => t.scope === "mapped"))
    throw new Error("Deploy a local policy with a mapped table first.")
  let id
  if (operation === "link") {
    if (!enabled) throw new Error(`First run goverun access ${app} viewer ${user}`)
    // As with local login, create the fictional account through Core. The
    // operator uses its own credentials for the mapping and prints no token.
    const session = await testSession()
    id = session.user.id
    await api("/auth/logout", { refreshToken: session.refreshToken })
  } else {
    const users = await api<{ id: string; email: string }[]>("/users")
    id = users.find(u => u.email === email)?.id
    if (!id) throw new Error("Unknown local test user.")
  }
  await api(`/apps/${app}/deployments/identities`, {
    user:id, customerId, action:operation, plan:policy.plan,
  })
  console.log(`${email} · ${operation}ed customer ${customerId}`)
}

async function login() {
  if (web) {
    const session = await testSession()
    const admin = token
    token = session.accessToken
    try {
      const result = await api<{ url: string }>(`/apps/${app}/web-session`, {})
      console.log(`Open this link within 90 seconds as ${email}\n${result.url}`)
    } finally {
      token = admin
      await api("/auth/logout", { refreshToken: session.refreshToken })
    }
    return
  }
  const { pathname, search } = new URL((await invitation()).magicLinkUrl)
  console.log(`Open this one-time link within 10 minutes as ${email}\n${origin}${pathname}${search}`)
}

type AuditRow = {
  changed_at: string
  operation: string
  actor_uid: string
  record_id: string
  table_name: string
  trigger_ref?: string
  new_record?: { title?: string; done?: boolean }
}

async function audit() {
  const [users, events] = await Promise.all([
    api<{ id: string; email: string }[]>("/users"),
    api<AuditRow[]>(`/audit?app_id=${app}&limit=20&order=desc`),
  ])
  const emails = new Map(users.map((actor) => [actor.id, actor.email]))
  if (!events.length) console.log(`No committed changes for ${app} yet.`)
  for (const event of events) {
    const row = event.new_record
    const state = typeof row?.done === "boolean" ? ` [${row.done ? "done" : "open"}]` : ""
    const details = row?.title ? JSON.stringify(row.title) + state : ""
    console.log(
      new Date(event.changed_at).toISOString(),
      emails.get(event.actor_uid) ?? event.actor_uid,
      event.operation,
      `${app}.${event.table_name}`,
      event.record_id,
      details,
      event.trigger_ref ?? "",
    )
  }
}

async function main() {
  const limit = { close: 0, deploy: 0, audit: 0, access: 2, login: 1, seed: 0, "link-user": 2, "unlink-user": 2 }[action]
  if (
    limit === undefined ||
    args.length > limit ||
    ![app, user].every((id) => /^[a-z][a-z0-9_]{0,30}$/.test(id))
  ) {
    throw new Error("Check the command and local user name with ./goverun help.")
  }
  if (action === "access" && !["editor", "editor-delete", "viewer", "none"].includes(args[0])) {
    throw new Error("Choose viewer, editor, editor-delete or none.")
  }
  if (mapping && (!/^[1-9]\d{0,18}$/.test(args[1]) || BigInt(args[1]) > 9223372036854775807n))
    throw new Error("Supply a local user and a positive customer ID.")
  if (signed) {
    if (!["deploy","close"].includes(action)) throw new Error("Use the authenticated CLI.")
    const payload = await Bun.stdin.bytes()
    const cut = payload.indexOf(10)
    if (cut < 1) throw new Error("Missing session.")
    token = new TextDecoder().decode(payload.subarray(0,cut)).trim()
    body = payload.subarray(cut+1)
    await api("/accounts")
  }
  if (action === "close" && web) {
    const db = new SQL(process.env.LOCAL_DATABASE_URL!)
    try {
      await db.begin(async tx => {
        await tx`UPDATE rootcx_system.orm_contracts SET enabled=false WHERE app_id=${app}`
        await tx`DELETE FROM pooled.workloads WHERE installation IN (
          SELECT id FROM rootcx_system.app_installations WHERE app_id=${app})`
        await tx.unsafe(`DO $$ BEGIN
          IF EXISTS (SELECT FROM pg_roles WHERE rolname='pool_${app}' AND shobj_description(oid,'pg_authid')='Goverun local app') THEN
            ALTER ROLE "pool_${app}" NOLOGIN;
          END IF;
        END $$`).simple()
      })
      await db`SELECT pg_terminate_backend(pid) FROM pg_stat_activity JOIN pg_roles ON usesysid=oid
        WHERE usename=${"pool_"+app} AND shobj_description(oid,'pg_authid')='Goverun local app'`
    } finally { await db.close() }
    return
  }
  if (signed) return execute()
  const session = await authenticate()
  token = session.accessToken
  try {
    await execute()
  } finally {
    await api("/auth/logout", { refreshToken: session.refreshToken })
  }
}

type Samples = Record<string, Array<{id: number | string}>>

// Only a new local app can get samples. A redeploy must never re-link a
// revoked identity or widen the developer's access. Core checks every batch.
async function installSamples(samples: Samples) {
  const policy = await localPolicy()
  if (!policy) throw new Error("An active local policy is required for synthetic data.")
  let customerId: string | undefined
  for (const [table, rows] of Object.entries(samples)) {
    const rule = policy.tables[table]
    if (rule?.scope === "mapped" && rule.owner === "id") {
      if (customerId || rows.length !== 1 || !Number.isSafeInteger(rows[0].id) || Number(rows[0].id) <= 0)
        throw new Error("Expected one synthetic customer for the local developer.")
      customerId = String(rows[0].id)
    } else if (rule?.scope !== "shared") throw new Error("Expected a shared catalog.")
    await api(`/apps/${app}/development-seed`, {table, rows})
    console.log(`Local sample · ${table} · ${rows.length} synthetic rows`)
  }
  if (customerId) await changeIdentity(true, customerId, "link")
}

async function execute() {
  let samples: Samples | undefined
  if (action === "seed") {
    const result = await api<{ imported: number }>(`/apps/${app}/development-seed`, await Bun.stdin.bytes())
    console.log(`Seeded ${app} · ${result.imported} synthetic rows`)
    return
  }
  if (web && action === "deploy") {
    const raw = body ? new TextDecoder().decode(body) : await Bun.stdin.text()
    const input = command === "import" ? JSON.parse(raw) : {}
    if (signed && input.localSamples) throw new Error("Synthetic samples are disabled.")
    if (input.localSamples) {
      const db = new SQL(process.env.LOCAL_DATABASE_URL!)
      try {
        const [prior] = await db`SELECT 1 FROM rootcx_system.orm_revisions WHERE app_id=${app}
          UNION ALL SELECT 1 FROM rootcx_system.app_installations WHERE app_id=${app} LIMIT 1`
        if (!prior) samples = input.localSamples
        else console.log("Redeploying · keeping existing data and identity links")
      } finally { await db.close() }
      delete input.localSamples
    }
    const contract = command === "import"
      ? await api<Contract>(`/apps/${app}/development-schema`,input)
      : parseContract(app,raw)
    if (command !== "import") await api("/apps", contract)
    const db = new SQL(process.env.LOCAL_DATABASE_URL!)
    const mapped = contract.collections?.some(t => t.scope === "mapped")
    const automatic = contract.collections?.some(t => "provision" in t && t.provision != null)
    let linked = false
    try {
      await provision(db, contract, process.env.CONNECTOR_SECRET ?? "")
      if (!signed && mapped && !automatic && !samples) {
        const [row] = await db`SELECT 1 FROM rootcx_system.orm_identities i
          JOIN rootcx_system.users u ON u.id=i.user_id WHERE i.app_id=${app} AND u.email=${email}`
        linked = Boolean(row)
      }
    } finally {
      await db.close()
    }
    entities = contract.dataContract.map((t) => t.entityName)
    console.log(`Deployed ${app} · http://${app.replaceAll("_", "-")}.localhost:${process.env.GOVERUN_WEB_PORT || "9101"}`)
    if (automatic) console.log("Goverun creates a private profile on first authorized use.")
    else if (signed && mapped) console.log("Private rows require a verified customer link.")
    else if (mapped && !samples)
      console.log(linked ? `Customer linked · ${email}` : `No customer linked to ${email}. Private customer rows are unavailable.`)
    console.log(`Inspect access    ./goverun access ${app}`)
    console.log(`View activity     ./goverun audit ${app}`)
  } else if (action === "deploy") {
    const archive = body ?? await Bun.stdin.bytes()
    const form = new FormData()
    form.set("archive", new Blob([archive]), "release.tar")
    const release = await api<{ digest: string }>(`/apps/${app}/releases`, form)
    console.log(`Deployed ${app} · ${release.digest.slice(7, 19)}`)
  } else {
    const installed = await api<{ dataContract: Entity[] }>(`/apps/${app}`)
    if (web) entities = installed.dataContract.map((t) => t.entityName)
  }
  if (signed) {
    console.log(`Open this app     ./goverun login ${app}`)
    return
  }
  if (action === "audit") {
    if (web) {
      const db = new SQL(process.env.LOCAL_DATABASE_URL!)
      try {
        await webAudit(db, app)
      } finally {
        await db.close()
      }
    }
    return audit()
  }
  const roles = await api<{ name: string; permissions: string[] }[]>("/roles")
  const current = roles.find((r) => r.name === role)
  const exists = Boolean(current)
  if (mapping) return changeIdentity(current?.permissions.includes(`app:${app}:invoke`) ?? false)
  if (action === "access") return changeAccess(args[0] as Mode, exists)
  if (web && current && !current.permissions.includes(`app:${app}:invoke`)) {
    const message = `Access is disabled for ${email}. Grant access with ./goverun access ${app} viewer ${user}`
    if (action === "deploy") return console.log(message)
    throw new Error(message)
  }
  if (action === "deploy" && !exists) {
    await changeAccess("editor", false)
    if (samples && user === "dev") await installSamples(samples)
  }
  if (action === "login" && !exists) throw new Error(`First run ./goverun access ${app} viewer ${user}`)
  await login()
}

main().catch((error) => {
  console.error(
    error.code === "ECONNREFUSED" || error.code === "ERR_POSTGRES_CONNECTION_CLOSED"
      ? "Start the server with ./goverun up."
      : error.message,
  )
  process.exitCode = 1
})
