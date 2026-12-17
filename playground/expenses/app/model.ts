export type Employee = "lea" | "paul"
export const people = ["lea", "paul"] as const
export const names = { lea: "Léa", paul: "Paul", sarah: "Sarah", agent: "Finance Agent" }
export const roles = {
  editor: "Editor",
  viewer: "Viewer",
  none: "No access",
  approve: "Can approve",
  disabled: "Cannot approve",
}
export const money = (cents: number) => "€" + (Number(cents) / 100).toFixed(2)
export type Entry = {
  at: string
  actor: keyof typeof names
  action: "GET" | "POST" | "approve" | "access"
  result: string
  trace: string
  record: string | null
}
export type Report = { title: string; cents: number; id: string }
export type Data = {
  status: number
  trace?: string
  rows?: Report[]
  query?: string
  pid?: number
  approved?: string[]
}
export type State = {
  data: Data
  comparison?: Record<Employee, Data>
  access: Record<Employee, "editor" | "viewer" | "none"> & { agent: "approve" | "disabled" }
  events: Entry[]
  result?: "approved" | "denied" | { status: number; code?: string }
}

export function tip(state: State, user: Employee, compared: boolean, pending: boolean) {
  const { events, data, access } = state
  const viewer = access[user] === "viewer"
  if (data.status === 403)
    return [
      "Access revoked",
      "Core stopped this request before it reached Expenses. Choose Viewer or Editor under Access to continue.",
    ]
  if (user === "lea" && !data.rows?.length)
    return viewer
      ? ["Léa can only read", "Give Léa the Editor role, then submit her expense."]
      : [
          "Submit Léa’s first expense",
          "You’re signed in as Léa. Submit her train ticket, then see what Paul can access.",
        ]
  if (user === "lea")
    return [
      "Switch to Paul",
      "Léa’s expense is saved. Select Paul in Expenses to open the same app with his account.",
    ]
  if (!data.rows?.length) {
    if (viewer && events.some((e) => e.actor === user && e.action === "POST" && e.result === "403"))
      return [
        "Give Paul the Editor role",
        "PostgreSQL blocked his write. Change Paul’s access in Goverun, then try the same expense again.",
      ]
    if (viewer)
      return [
        "Try submitting Paul’s taxi",
        "Paul sees only his own expenses. As a Viewer, can he submit a taxi receipt?",
      ]
    return ["Submit Paul’s expense", "Paul can now write his own expenses. The app is still running the same code."]
  }
  if (!compared)
    return [
      "Compare what they can see",
      "Run the same SQL as both employees. There’s no employee filter in the query.",
    ]
  if (!pending)
    return [
      "See who approved the expense",
      "Expand the approval in Activity to find the tool call and the record created on Sarah’s behalf.",
    ]
  if (access.agent === "disabled")
    return events.find((e) => e.action === "approve" || (e.action === "access" && e.actor === "agent"))?.actor ===
      "sarah"
      ? [
          "Restore the agent’s permission",
          "Turn approval back on, then ask as Sarah again. Both the person and the agent need permission.",
        ]
      : [
          "Ask as Sarah",
          "Sarah can approve expenses. Can the Finance Agent still act for her after you remove its permission?",
        ]
  if (events.some((e) => e.actor === "sarah" && e.action === "approve" && e.result === "denied"))
    return [
      "Ask as Sarah again",
      "Sarah and the Finance Agent can now both approve expenses. Check the result in Activity.",
    ]
  if (events.some((e) => e.actor === "paul" && e.action === "approve" && e.result === "denied"))
    return [
      "Turn off agent approvals",
      "Paul can’t borrow the agent’s permission. Now turn off approvals for the agent and try as Sarah, a manager.",
    ]
  return [
    "Can Paul approve his own expense?",
    "Ask the Finance Agent as Paul. The agent has approval rights, but Paul doesn’t.",
  ]
}
