import "server-only"
import { headers } from "next/headers"
import postgres from "postgres"

// Next.js may bundle Server Actions and page rendering independently.
const runtime = globalThis as typeof globalThis & { taskPool?: postgres.Sql }
const sql = (runtime.taskPool ??= postgres(process.env.DATABASE_URL!, {
  max: 8,
  prepare: false,
  idle_timeout: 20,
  connect_timeout: 5,
}))
export const table = sql(`${process.env.GOVERUN_APP}.tasks`)

export async function transaction<T>(run: (tx: postgres.TransactionSql, owner: string) => Promise<T>) {
  const request = await headers()
  const ticket = request.get("x-goverun-ticket")
  const owner = request.get("x-goverun-user")
  if (!owner || !ticket) throw new Error("Open the app through Goverun.")
  return sql.begin(async (tx) => {
    await tx`select pooled.bind(${ticket})`
    return run(tx, owner)
  })
}
