import { SQL } from "bun"
import { createHash, randomBytes } from "node:crypto"
import { parseContract, provision } from "../web"

const db = new SQL(process.env.LOCAL_DATABASE_URL!)
const app = "expenses"
const agentRole = "app:assistant:agent"
const roles = {
  lea: "local:expenses:lea",
  paul: "local:expenses:paul",
  sarah: "local:expenses:sarah",
  operator: "admin",
}
const approval = "app:expenses:approvals.create"
const write = "app:expenses:reports.create.own"
const invoke = ["app:assistant:invoke", "tool:mutate_data", "app:expenses:invoke"]
const viewer = [...invoke, "app:expenses:reports.read.own", "app:expenses:approvals.read.own"]
const editor = [...viewer, write, "app:expenses:reports.update.own"]
const approver = [...invoke, "app:expenses:approvals.read", approval]
const modes = { editor, viewer, none: [], approve: approver, disabled: invoke }

type User = keyof typeof roles
export type Employee = "lea" | "paul"
type Session = { accessToken: string; user: { id: string }; until: number; cookie?: string }
const sessions = new Map<User, Session>()
const origin = "http://expenses.localhost:9101"

async function request(path: string, data?: object, token?: string, method = data ? "POST" : "GET") {
  return fetch("http://core:9100/api/v1" + path, {
    method,
    redirect: "error",
    signal: AbortSignal.timeout(15000),
    headers: { "Content-Type": "application/json", ...(token && { Authorization: "Bearer " + token }) },
    body: JSON.stringify(data),
  })
}

async function checked(response: Response) {
  if (!response.ok) throw new Error(new URL(response.url).pathname + " returned " + response.status)
  return response.json()
}

// Like the Compose operator, only this local service can create test sessions.
async function session(user: User) {
  const cached = sessions.get(user)
  if (cached && cached.until > Date.now()) return cached
  const token = randomBytes(32).toString("base64url")
  const hash = createHash("sha256").update(token).digest("hex")
  await db`INSERT INTO rootcx_system.magic_link_tokens (token_hash, email, roles, created_by, expires_at)
    VALUES (decode(${hash}, 'hex'), ${user + "@expenses.test"}, ARRAY[${roles[user]}]::text[],
    '00000000-0000-0000-0000-000000000001', now() + interval '1 minute')`
  const {
    accessToken,
    expiresIn,
    user: identity,
  } = await checked(await request("/auth/magic-link/consume", { token }))
  const value: Session = { accessToken, user: identity, until: Date.now() + (expiresIn - 30) * 1000 }
  sessions.set(user, value)
  return value
}

async function admin(path: string, data?: object, method?: string) {
  return checked(await request(path, data, (await session("operator")).accessToken, method))
}

export async function setup() {
  const contract = parseContract(app, await Bun.file("/playground/expenses/manifest.json").text())
  const [installed] = await db`SELECT id FROM rootcx_system.apps WHERE id='expenses'`
  if (!installed) await admin("/apps", contract)
  await provision(db, contract, process.env.CONNECTOR_SECRET!)
  await db`CREATE UNIQUE INDEX IF NOT EXISTS one_approval ON expenses.approvals(report_id)`
  await db`CREATE TABLE IF NOT EXISTS public.playground_changes (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(), at timestamptz NOT NULL DEFAULT clock_timestamp(),
    subject text NOT NULL, mode text NOT NULL)`
  const current = await admin("/roles")
  const exists = (name: string) => current.some((r) => r.name === name)
  if (!exists(agentRole)) throw new Error("Finance Agent has not started.")
  if (!exists(roles.sarah)) {
    await admin("/roles/" + agentRole, { permissions: approver }, "PATCH")
  }
  for (const [name, permissions] of [
    [roles.lea, editor],
    [roles.paul, viewer],
    [roles.sarah, approver],
  ] as const) {
    if (!exists(name)) await admin("/roles", { name, permissions })
  }
  for (const user of ["lea", "paul", "sarah"] as const) await session(user)
}

export async function access() {
  const current = await admin("/roles")
  const permissions = (name: string) => current.find((r) => r.name === name).permissions as string[]
  function mode(name: Employee) {
    const rights = permissions(roles[name])
    return !rights.includes("app:expenses:invoke") ? "none" : rights.includes(write) ? "editor" : "viewer"
  }
  return {
    lea: mode("lea"),
    paul: mode("paul"),
    agent: permissions(agentRole).includes(approval) ? "approve" : "disabled",
  }
}

export async function grant(target: Employee | "agent", mode: keyof typeof modes) {
  const role = target === "agent" ? agentRole : roles[target]
  await admin("/roles/" + role, { permissions: modes[mode] }, "PATCH")
  if ((await access())[target] !== mode) throw new Error("Role update could not be verified.")
  // This is the playground operator's log, separate from Core's request and record audit.
  await db`INSERT INTO public.playground_changes(subject,mode) VALUES (${target},${mode})`
}

async function ingress(path: string, cookie?: string, body?: string) {
  return fetch("http://core:9101" + path, {
    method: body ? "POST" : "GET",
    body,
    redirect: "error",
    signal: AbortSignal.timeout(20000),
    headers: { host: new URL(origin).host, origin, "content-type": "application/json", ...(cookie && { cookie }) },
  })
}

export async function expense(user: Employee, input?: { title: string; cents: number }) {
  const actor = await session(user)
  if (!actor.cookie) {
    const start = await request("/apps/expenses/web-session", {}, actor.accessToken)
    if (start.status === 403) return { status: 403 }
    const { url } = await checked(start)
    const login = await ingress("/.goverun/login", undefined, new URL(url).hash.slice(1))
    if (login.status !== 204) throw new Error("Web login failed with " + login.status)
    actor.cookie = login.headers.get("set-cookie")!.split(";")[0]
  }
  const response = await ingress("/api/expenses", actor.cookie, JSON.stringify(input))
  const trace = response.headers.get("x-goverun-trace")
  if (response.status === 403) {
    const rejected = await response.json().catch(() => null)
    return { status: 403, trace, code: rejected?.code }
  }
  return { status: response.status, trace, ...(await checked(response)) }
}

export async function delegate(user: "paul" | "sarah", report: string) {
  // Never send the agent an arbitrary record or owner supplied by the browser.
  const visible = await expense("paul")
  if (!visible.rows?.some((row) => row.id === report) || visible.approved.includes(report))
    throw new Error("Select an open expense.")
  const owner = (await session("paul")).user.id
  const id = crypto.randomUUID()
  const invocation = await request(
    "/apps/assistant/agent/invoke",
    {
      session_id: id,
      message: report + " " + owner,
    },
    (await session(user)).accessToken,
  )
  if (!invocation.ok) throw new Error("Agent returned " + invocation.status)
  // Drain the Core event stream before checking the persisted tool outcome.
  await invocation.text()
  const [tool] = await db`SELECT status, error FROM rootcx_system.agent_tool_calls
    WHERE session_id=${id} AND tool_name='mutate_data'`
  if (tool?.status === "failed" && tool.error === "delegated collection permission denied") return "denied"
  if (tool?.status !== "completed") throw new Error("Finance Agent could not complete its tool call.")
  const [commit] = await db`SELECT a.record_id FROM rootcx_system.audit_log a
    JOIN rootcx_system.users u ON a.actor_uid=u.id
    WHERE a.table_schema='expenses' AND a.table_name='approvals' AND a.operation='INSERT'
    AND a.new_record->>'report_id'=${report} AND u.email='agent+assistant@localhost'
    AND a.delegator_uid=${(await session(user)).user.id}`
  if (!commit) throw new Error("Missing delegated audit record.")
  return "approved"
}

export async function activity(trace?: string) {
  // The ingress finalizes HTTP audit rows asynchronously after the body is sent.
  if (trace) {
    for (let attempt = 0; attempt < 10; attempt++) {
      const [row] = await db`SELECT status FROM pooled.http_audit WHERE trace=${trace}`
      if (row?.status) break
      await Bun.sleep(10)
    }
  }
  return db`
    SELECT * FROM (
      SELECT h.started_at AS at, split_part(u.email,'@',1) AS actor, h.verb AS action,
             h.status::text AS result, h.trace AS trace, a.record_id AS record
      FROM pooled.http_audit h JOIN rootcx_system.users u ON u.id=h.actor
      LEFT JOIN rootcx_system.audit_log a ON a.trigger_ref=h.trace::text AND a.table_schema='expenses'
      WHERE h.route='web' AND h.source_app='expenses' AND h.status IS NOT NULL
      UNION ALL
      SELECT at, subject, 'access', mode, id, NULL FROM public.playground_changes
      UNION ALL
      SELECT t.created_at, split_part(u.email,'@',1), 'approve',
        CASE WHEN t.status='completed' THEN 'approved'
             WHEN t.error = 'delegated collection permission denied' THEN 'denied' ELSE t.status END,
        t.id, a.record_id
      FROM rootcx_system.agent_tool_calls t JOIN rootcx_system.agent_sessions s ON t.session_id=s.id
      JOIN rootcx_system.users u ON s.user_id=u.id
      LEFT JOIN rootcx_system.audit_log a ON t.status='completed' AND a.table_schema='expenses'
        AND a.table_name='approvals' AND a.delegator_uid=s.user_id AND a.operation='INSERT'
        AND a.new_record->>'report_id'=t.input->'data'->>'report_id'
      WHERE s.app_id='assistant' AND t.tool_name='mutate_data'
    ) events ORDER BY at DESC LIMIT 50`
}
