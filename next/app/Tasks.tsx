"use client"

import { type FormEvent, useState } from "react"
import { saveTask } from "./actions"
import { Badge, Button, Checkbox, Input } from "@rootcx/ui"
import { IconLayersIntersect, IconListCheck, IconPlus } from "@tabler/icons-react"
import manifest from "../manifest.json"
const { appId } = manifest

const heading = "Release checklist"
export type Task = { id: string; title: string; done: boolean }

export default function Tasks({ email, initial }: { email: string; initial: Task[] }) {
  const [tasks, setTasks] = useState(initial)
  const [title, setTitle] = useState("")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const open = tasks.filter((task) => !task.done).length

  async function save(input: Parameters<typeof saveTask>[0]) {
    if (busy) return
    setBusy(true)
    setError("")
    try {
      const { task, error } = await saveTask(input)
      if (!task) return setError(error!)
      if ("title" in input) {
        setTasks((rows) => [task, ...rows])
        setTitle("")
      } else {
        setTasks((rows) => rows.map((row) => (row.id === task.id ? task : row)))
      }
    } catch {
      setError("Session unavailable. Sign in again.")
    } finally {
      setBusy(false)
    }
  }

  function add(event: FormEvent) {
    event.preventDefault()
    if (title.trim()) void save({ title })
  }

  return (
    <div className="min-h-screen bg-background text-foreground">
      <header className="border-b">
        <div className="mx-auto flex h-16 max-w-5xl items-center gap-3 px-5 text-sm">
          <IconLayersIntersect size={22} aria-hidden />
          <span className="font-semibold">Goverun</span>
          <span className="text-muted-foreground">/</span>
          <span className="truncate">{appId}</span>
          <span className="ml-auto truncate text-xs text-muted-foreground">{email}</span>
        </div>
      </header>
      <main className="mx-auto max-w-2xl space-y-6 px-5 py-12 md:py-24">
        <div className="flex items-center justify-between gap-3">
          <h1 className="text-3xl font-semibold tracking-tight">{heading}</h1>
          <Badge variant="secondary">{open} open</Badge>
        </div>
        <form className="flex gap-2" onSubmit={add}>
          <Input
            aria-label="Task title"
            placeholder="What needs doing?"
            maxLength={140}
            disabled={busy}
            value={title}
            onChange={(event) => setTitle(event.target.value)}
          />
          <Button type="submit" disabled={busy || !title.trim()}>
            <IconPlus />
            Add task
          </Button>
        </form>
        {error && (
          <p role="alert" className="text-sm text-destructive">
            {error}
          </p>
        )}
        {tasks.length > 0 ? (
          <ul className="divide-y border-y">
            {tasks.map((task) => (
              <li key={task.id}>
                <label className="flex cursor-pointer items-center gap-3 py-4 text-sm">
                  <Checkbox
                    checked={task.done}
                    disabled={busy}
                    onCheckedChange={() => void save({ id: task.id, done: !task.done })}
                  />
                  <span className={task.done ? "break-all text-muted-foreground line-through" : "break-all"}>
                    {task.title}
                  </span>
                </label>
              </li>
            ))}
          </ul>
        ) : (
          !error && (
            <div className="flex flex-col items-center gap-2 rounded-xl border border-dashed py-12 text-muted-foreground">
              <IconListCheck size={26} aria-hidden />
              <p role="status" className="text-sm">
                No tasks yet
              </p>
            </div>
          )
        )}
      </main>
    </div>
  )
}
