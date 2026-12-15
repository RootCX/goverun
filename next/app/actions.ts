"use server"

import { transaction, table } from "./database"
import type { Task } from "./Tasks"

export async function saveTask(input: { title: string } | { id: string; done: boolean }) {
  try {
    const changed = await transaction(async (tx, owner) => {
      if ("title" in input) {
        const title = input.title.trim()
        if (!title || title.length > 140) throw new Error("Invalid title")
        return (
          await tx<Task[]>`insert into ${table} (title,owner_id,done)
          values (${title},${owner},false) returning id,title,done`
        )[0]
      }
      return (
        await tx<Task[]>`update ${table} set done=${input.done}
        where id=${input.id} returning id,title,done`
      )[0]
    })
    return changed ? { task: changed } : { error: "Task missing or access denied." }
  } catch (error) {
    if ((error as { code?: string }).code === "42501") {
      return { error: "Permission denied. Your role doesn’t allow this action." }
    }
    return { error: "Couldn’t save the task. Refresh and try again." }
  }
}
