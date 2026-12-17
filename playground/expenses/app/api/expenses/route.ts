import { transaction } from "../../database"

// Execute exactly the SQL shown in the playground. PostgreSQL determines visibility.
const query = "SELECT id, title, cents FROM expenses.reports ORDER BY title"

async function expenses(request?: Request) {
  const input = request ? await request.json() : null
  if (
    request &&
    (!input ||
      typeof input.title !== "string" ||
      !input.title.trim() ||
      input.title.length > 64 ||
      !Number.isSafeInteger(input.cents) ||
      input.cents < 1 ||
      input.cents > 9999999)
  )
    return new Response(null, { status: 400 })
  try {
    const data = await transaction(async (tx, owner) => {
      if (input) {
        await tx`insert into expenses.reports (owner_id, title, cents)
          values (${owner}, ${input.title.trim()}, ${input.cents})`
      }
      const rows = await tx.unsafe(query)
      const [session] = await tx`select pg_backend_pid() as pid`
      const approvals = await tx`select report_id from expenses.approvals`
      return { rows, query, pid: session.pid, approved: approvals.map((a) => a.report_id) }
    })
    return Response.json(data)
  } catch (error) {
    if ((error as { code?: string }).code === "42501") return Response.json({ code: "42501" }, { status: 403 })
    throw error
  }
}

export function GET() {
  return expenses()
}
export function POST(request: Request) {
  return expenses(request)
}
