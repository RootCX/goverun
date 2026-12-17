import { useState } from "react"
import { IconActivity, IconChevronRight } from "@tabler/icons-react"
import { names, roles, type Entry } from "./model"

function Event({ event }: { event: Entry }) {
  const { actor, action, result, at, trace, record } = event
  const blocked = result === "403" || result === "denied"
  const title =
    action === "access"
      ? "Access changed for " + names[actor]
      : action === "approve"
        ? "Finance Agent for " + names[actor]
        : names[actor] + (action === "POST" ? " · Submit expense" : " · Open expenses")
  const label =
    action === "access"
      ? roles[result]
      : blocked
        ? "Denied"
        : result === "approved"
          ? "Approved"
          : result === "200"
            ? record
              ? "Saved"
              : "Allowed"
            : result
  const source =
    action === "access"
      ? "Playground operator"
      : action === "approve"
        ? "Core · mutate_data · expenses.approvals"
        : "Core · " + action + " /api/expenses · HTTP " + result
  return (
    <details>
      <summary>
        <time dateTime={at}>{new Date(at).toLocaleTimeString("en-GB")}</time>
        <span>{title}</span>
        <b className={action === "access" ? "blue" : blocked ? "bad" : "good"}>{label}</b>
        <IconChevronRight size={16} />
      </summary>
      <div className="proof">
        {source}
        <code>
          {action === "access" ? "Change" : action === "approve" ? "Tool call" : "Trace"} · {trace}
        </code>
        {record && (
          <code>
            INSERT expenses.{action === "approve" ? "approvals" : "reports"} · {record}
          </code>
        )}
      </div>
    </details>
  )
}

export default function Activity({ events }: { events: Entry[] }) {
  const [reads, setReads] = useState(false)
  const important = events.filter((e) => e.action !== "GET" || e.result !== "200")
  return (
    <section className="activity">
      <h2>
        <IconActivity />
        Activity
        {important.length > 0 && (
          <button aria-pressed={reads} onClick={() => setReads(!reads)}>
            {reads ? "Hide reads" : "Show reads"}
          </button>
        )}
      </h2>
      <div className="feed">
        {(reads ? events : important.length ? important : events.slice(0, 1)).map((e) => (
          <Event key={e.trace} event={e} />
        ))}
        {!events.length && <p>Submit an expense to see the request and its database record.</p>}
      </div>
    </section>
  )
}
