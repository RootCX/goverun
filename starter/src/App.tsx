import { type FormEvent, useEffect, useState } from "react"
import { type AuthUser, RuntimeApiError, useRuntimeClient } from "@rootcx/sdk"
import { Badge, Button, Checkbox, Input } from "@rootcx/ui"
import { IconLayersIntersect, IconListCheck, IconPlus } from "@tabler/icons-react"
import { appId } from "../manifest.json"

const heading = "My tasks"
type Task = { id: string, title: string, done: boolean }

function message(error: unknown) {
  if (error instanceof RuntimeApiError && error.status === 403) {
    return "Permission denied. Your role doesn’t allow this action."
  }
  if (error instanceof RuntimeApiError && error.status === 404) {
    return "This task no longer exists or you don’t have permission to change it."
  }
  return "Couldn’t complete the request. Refresh the page and try again."
}

export default function App({ user }: { user: AuthUser }) {
  const client = useRuntimeClient()
  const [tasks, setTasks] = useState<Task[]>([])
  const [title, setTitle] = useState("")
  const [busy, setBusy] = useState(true)
  const [error, setError] = useState("")
  const open = tasks.filter(task => !task.done).length

  useEffect(() => {
    client.listRecords<Task>(appId, "tasks", { sort: "created_at", order: "desc" })
      .then(setTasks)
      .catch(error => setError(message(error)))
      .finally(() => setBusy(false))
  }, [client])

  async function save(change: () => Promise<void>) {
    setBusy(true)
    setError("")
    try {
      await change()
    } catch (error) {
      setError(message(error))
    } finally {
      setBusy(false)
    }
  }

  function add(event: FormEvent) {
    event.preventDefault()
    if (!title.trim() || busy) return
    void save(async () => {
      const row = await client.createRecord<Task>(appId, "tasks", {
        title: title.trim(), owner_id: user.id, done: false,
      })
      setTasks(rows => [row, ...rows])
      setTitle("")
    })
  }

  function toggle(task: Task) {
    void save(async () => {
      const updated = await client.updateRecord<Task>(appId, "tasks", task.id, { done: !task.done })
      setTasks(rows => rows.map(row => row.id === task.id ? updated : row))
    })
  }

  return (
    <div className="min-h-screen bg-background text-foreground">
      <header className="border-b">
        <div className="mx-auto flex h-16 max-w-5xl items-center gap-3 px-5 text-sm">
          <IconLayersIntersect size={22} aria-hidden />
          <span className="font-semibold">Goverun</span>
          <span className="text-muted-foreground">/</span>
          <span className="truncate">{appId}</span>
          <span className="ml-auto truncate text-xs text-muted-foreground">{user.email}</span>
        </div>
      </header>
      <main className="mx-auto max-w-2xl space-y-6 px-5 py-12 md:py-24">
        <div className="flex items-center justify-between gap-3">
          <h1 className="text-3xl font-semibold tracking-tight">{heading}</h1>
          <Badge variant="secondary">{open} open</Badge>
        </div>
        <form className="flex gap-2" onSubmit={add}>
          <Input aria-label="Task title" placeholder="What needs doing?" maxLength={140}
            disabled={busy} value={title} onChange={event => setTitle(event.target.value)} />
          <Button type="submit" disabled={busy || !title.trim()}><IconPlus />Add task</Button>
        </form>
        {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
        {tasks.length > 0 ? (
          <ul className="divide-y border-y">
            {tasks.map(task => (
              <li key={task.id}>
                <label className="flex cursor-pointer items-center gap-3 py-4 text-sm">
                  <Checkbox checked={task.done} disabled={busy} onCheckedChange={() => toggle(task)} />
                  <span className={task.done ? "break-all text-muted-foreground line-through" : "break-all"}>
                    {task.title}
                  </span>
                </label>
              </li>
            ))}
          </ul>
        ) : !error && (
          <div className="flex flex-col items-center gap-2 rounded-xl border border-dashed py-12 text-muted-foreground">
            <IconListCheck size={26} aria-hidden />
            <p role="status" className="text-sm">{busy ? "Loading tasks…" : "No tasks yet"}</p>
          </div>
        )}
      </main>
    </div>
  )
}
