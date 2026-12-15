import { headers } from "next/headers"
import { table, transaction } from "./database"
import Tasks, { type Task } from "./Tasks"

export default async function Page() {
  const request = await headers()
  const rows = await transaction(async (tx) =>
    Array.from(await tx<Task[]>`select id, title, done from ${table} order by title, id`),
  )
  return <Tasks email={request.get("x-goverun-email")!} initial={rows} />
}
