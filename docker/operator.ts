import { SQL } from "bun"
import { createHash, randomBytes } from "node:crypto"
import { parseContract, provision, webAudit, type Contract, type Entity } from "./web"

const web = process.env.GOVERUN_WEB === "1"
let entities = ["tasks"]
const origin = "http://127.0.0.1:9100"
const [command, app, ...args] = process.argv.slice(2)
const action = command === "import" ? "deploy" : command
const user = (action === "access" ? args[1] : args[0]) ?? "dev"
const role = `local:${app}:${user}`
const email = `${user}@${app}.test`
const modes = {
  viewer: ["read"],
  editor: ["read", "create", "update"],
  none: [],
}
type Mode = keyof typeof modes

let token = ""
async function api<T>(path: string, data?: object, method = data ? "POST" : "GET"): Promise<T> {
  const headers = new Headers()
  if (token) headers.set("Authorization", `Bearer ${token}`)
  if (data && !(data instanceof FormData)) headers.set("Content-Type", "application/json")
  const response = await fetch(`http://core:9100/api/v1${path}`, {
    method,
    headers,
    body: data instanceof FormData ? data : JSON.stringify(data),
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

async function changeAccess(mode: Mode, exists: boolean) {
  const permissions = entities.flatMap((table) => modes[mode].map((op) => `app:${app}:${table}.${op}.own`))
  if (web && mode !== "none") permissions.push(`app:${app}:invoke`)
  if (exists) await api(`/roles/${encodeURIComponent(role)}`, { permissions }, "PATCH")
  else await api("/roles", { name: role, permissions })
  console.log(`${email} · ${mode}`)
}

async function login() {
  const link = await api<{ magicLinkUrl: string }>("/auth/magic-link/generate", {
    email,
    roles: [role],
    tokenDelivery: "nonce",
    expiresInSeconds: 600,
    redirectUri: `${origin}/apps/${app}/`,
  })
  if (web) {
    const raw = new URL(link.magicLinkUrl).searchParams.get("token")
    const session = await api<{ accessToken: string; refreshToken: string }>("/auth/magic-link/consume", {
      token: raw,
    })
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
  const { pathname, search } = new URL(link.magicLinkUrl)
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
  const limit = { close: 0, deploy: 0, audit: 0, access: 2, login: 1 }[action]
  if (
    limit === undefined ||
    args.length > limit ||
    ![app, user].every((id) => /^[a-z][a-z0-9_]{0,30}$/.test(id))
  ) {
    throw new Error("Check the command and local user name with ./goverun help.")
  }
  if (action === "access" && !Object.hasOwn(modes, args[0])) {
    throw new Error("Choose editor, viewer or none.")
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
  const session = await authenticate()
  token = session.accessToken
  try {
    await execute()
  } finally {
    await api("/auth/logout", { refreshToken: session.refreshToken })
  }
}

async function execute() {
  if (web && action === "deploy") {
    const raw = await Bun.stdin.text()
    const contract = command === "import"
      ? await api<Contract>(`/apps/${app}/development-schema`,JSON.parse(raw))
      : parseContract(app,raw)
    if (command !== "import") await api("/apps", contract)
    const db = new SQL(process.env.LOCAL_DATABASE_URL!)
    try {
      await provision(db, contract, process.env.CONNECTOR_SECRET ?? "")
    } finally {
      await db.close()
    }
    entities = contract.dataContract.map((t) => t.entityName)
    console.log(`Deployed ${app} · http://${app.replaceAll("_", "-")}.localhost:9101`)
  } else if (action === "deploy") {
    const archive = await Bun.stdin.bytes()
    const form = new FormData()
    form.set("archive", new Blob([archive]), "release.tar")
    const release = await api<{ digest: string }>(`/apps/${app}/releases`, form)
    console.log(`Deployed ${app} · ${release.digest.slice(7, 19)}`)
  } else {
    const installed = await api<{ dataContract: Entity[] }>(`/apps/${app}`)
    if (web) entities = installed.dataContract.map((t) => t.entityName)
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
  if (action === "access") return changeAccess(args[0] as Mode, exists)
  if (web && current && !current.permissions.includes(`app:${app}:invoke`)) {
    const message = `Access is disabled for ${email}. Grant access with ./goverun access ${app} viewer ${user}`
    if (action === "deploy") return console.log(message)
    throw new Error(message)
  }
  if (action === "deploy" && !exists) await changeAccess("editor", false)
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
