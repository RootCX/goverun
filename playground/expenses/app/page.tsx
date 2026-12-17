"use client"

import { useEffect, useRef, useState } from "react"
import { Button, Input } from "@rootcx/ui"
import {
  IconArrowRight,
  IconCheck,
  IconChevronDown,
  IconDatabase,
  IconLock,
  IconReceipt,
  IconRobot,
  IconShieldCheck,
  IconTrain,
  IconCar,
  IconX,
} from "@tabler/icons-react"
import Activity from "./Activity"
import { money, names, people, roles, tip, type Employee, type State } from "./model"

function Header() {
  const dialog = useRef<HTMLDialogElement>(null)
  return (
    <>
      <header>
        <svg width="30" height="28" viewBox="0 0 30 28" aria-hidden="true">
          <path d="M10 3H3v22h7M20 3h7v22h-7" stroke="#439cfb" strokeWidth="3.6" fill="none" />
        </svg>
        <strong>Goverun</strong>
        <span>Playground</span>
        <small>Local demo · Test accounts</small>
        <button onClick={() => dialog.current?.showModal()}>
          Use your own app <IconArrowRight size={17} />
        </button>
      </header>
      <dialog ref={dialog} aria-label="Build with Goverun">
        <button className="close" aria-label="Close" onClick={() => dialog.current?.close()}>
          <IconX />
        </button>
        <h2>Build with Goverun</h2>
        <p>These commands run outside the playground. You’ll need Bash, OpenSSL and free ports 9100 and 9101.</p>
        <h3>Create a Next.js app</h3>
        <code>npx goverun init my-app</code>
        <p>Creates a task list in my-app/. Open the printed link to sign in with a local test account.</p>
        <h3>Deploy an existing app</h3>
        <code>npx goverun deploy</code>
        <p>
          Run it from a project with a Dockerfile listening on 0.0.0.0:8080. For database policies, add a data
          contract and bind each transaction to the request.
        </p>
        <a href="https://github.com/RootCX/goverun#connect-your-orm" target="_blank" rel="noreferrer">
          Connect your ORM <IconArrowRight size={16} />
        </a>
      </dialog>
    </>
  )
}

function Comparison({ comparison }: Pick<State, "comparison">) {
  return (
    <section className="comparison" aria-live="polite">
      <h3>SQL results by account</h3>
      <code>{comparison.lea.query ?? comparison.paul.query ?? "Both accounts have been revoked."}</code>
      {people.map((person) => {
        const { rows, pid } = comparison[person]
        return (
          <div key={person}>
            <strong>{names[person]}</strong>
            <span>{rows ? rows.map((row) => row.title).join(", ") || "No rows" : "Access denied"}</span>
            {rows && <b>{money(rows.reduce((total, row) => total + Number(row.cents), 0))}</b>}
            {pid && <small>PID {pid}</small>}
          </div>
        )
      })}
      <p>
        PostgreSQL applies row-level security using the identity bound to each transaction.
        {comparison.lea.pid &&
          comparison.lea.pid === comparison.paul.pid &&
          " Both used the same database connection."}
      </p>
    </section>
  )
}

const drafts = { lea: { title: "Train ticket", amount: "42.00" }, paul: { title: "Taxi", amount: "15.50" } }

export default function Playground() {
  const [user, setUser] = useState<Employee>("lea")
  const [state, setState] = useState<State>()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const [compared, setCompared] = useState(false)
  const [draft, setDraft] = useState(drafts.lea)
  const [delegate, setDelegate] = useState("")

  async function run(action: string, args: Record<string, unknown> = {}, person: Employee = user) {
    if (busy) return
    setBusy(true)
    setError("")
    try {
      const response = await fetch("/play", {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-Playground": sessionStorage.playground ?? "" },
        body: JSON.stringify({ action, user: person, ...args }),
      })
      if (response.status === 403) return setError("Open the private link printed by npx goverun demo.")
      if (!response.ok) throw new Error()
      const next: State = await response.json()
      setState(next)
      if (action === "compare") setCompared(true)
      if (person !== user || !state) {
        setDraft(next.data.rows?.length ? { title: "", amount: "" } : drafts[person])
        setUser(person)
      }
      if (action === "delegate") setDelegate(names[String(args.target)])
      if (action === "submit" && typeof next.result === "object" && next.result.status === 200) {
        setDraft({ title: "", amount: "" })
        setCompared(false)
      }
    } catch {
      setError("Couldn’t confirm the result. Refresh to check Activity before retrying.")
    } finally {
      setBusy(false)
    }
  }

  useEffect(() => {
    if (location.hash) {
      sessionStorage.playground = location.hash.slice(1)
      history.replaceState(null, "", "/")
    }
    void run("view")
  }, [])

  if (!state)
    return (
      <>
        <Header />
        <main>
          <p role="status">{error || "Opening Léa’s expenses…"}</p>
        </main>
      </>
    )
  const { data, result, access, comparison, events } = state
  const rows = data.rows ?? []
  const pending = rows.find((row) => !data.approved.includes(row.id))
  const [title, description] = tip(state, user, compared, !!pending)
  const denied = typeof result === "object" && result.status === 403
  const amount = Math.round(Number(draft.amount) * 100)
  return (
    <>
      <Header />
      <main aria-busy={busy}>
        <section className="guide" aria-live="polite">
          <h1>{title}</h1>
          <p>{description}</p>
        </section>
        {error && (
          <p className="bad" role="alert">
            {error}
          </p>
        )}
        <div className="workspace">
          <section className="expenses">
            <div className="heading">
              <h2>
                <IconReceipt />
                Expenses
              </h2>
              <div className="switch" aria-label="View expenses as" role="group">
                {people.map((person) => (
                  <button
                    key={person}
                    aria-pressed={person === user}
                    disabled={busy}
                    onClick={() => run("view", {}, person)}
                  >
                    {names[person]}
                  </button>
                ))}
              </div>
            </div>
            {data.status === 403 ? (
              <p className="blocked bad">
                <IconLock />
                Access denied · HTTP 403
              </p>
            ) : (
              <>
                <form
                  onSubmit={(event) => {
                    event.preventDefault()
                    if (draft.title.trim()) void run("submit", { title: draft.title, cents: amount })
                  }}
                >
                  <label>
                    Description
                    <Input
                      required
                      maxLength={64}
                      value={draft.title}
                      placeholder="Expense name"
                      disabled={busy}
                      onChange={(event) => setDraft({ ...draft, title: event.target.value })}
                    />
                  </label>
                  <label>
                    Amount (€)
                    <Input
                      required
                      type="number"
                      step=".01"
                      min=".01"
                      max="99999.99"
                      value={draft.amount}
                      placeholder="0.00"
                      disabled={busy}
                      onChange={(event) => setDraft({ ...draft, amount: event.target.value })}
                    />
                  </label>
                  <Button type="submit" disabled={busy || !draft.title.trim() || !(amount > 0)}>
                    Submit expense
                  </Button>
                </form>
                {denied && (
                  <p className="bad" role="alert">
                    Permission denied.{" "}
                    {result.code === "42501" ? "PostgreSQL blocked the insert (42501)." : "Access was revoked."}
                  </p>
                )}
                <div className="reports">
                  <h3>
                    {names[user]}’s expenses <span>{rows.length}</span>
                  </h3>
                  {!rows.length && <p>No expenses yet for {names[user]}.</p>}
                  {rows.map((row) => (
                    <div className="report" key={row.id}>
                      {row.title === "Taxi" ? (
                        <IconCar />
                      ) : row.title === "Train ticket" ? (
                        <IconTrain />
                      ) : (
                        <IconReceipt />
                      )}
                      <strong>{row.title}</strong>
                      {data.approved.includes(row.id) ? (
                        <span className="good">Approved</span>
                      ) : (
                        <span>Submitted</span>
                      )}
                      <b>{money(row.cents)}</b>
                    </div>
                  ))}
                </div>
              </>
            )}
            {comparison && <Comparison comparison={comparison} />}
            {user === "paul" && pending && compared && (
              <div className="delegate">
                <h3>
                  <IconRobot />
                  Ask the Finance Agent to approve “{pending.title}”
                </h3>
                <p>Paul submitted it. Sarah is his manager and can approve expenses.</p>
                <div className="buttons">
                  {["paul", "sarah"].map((target) => (
                    <Button
                      variant="outline"
                      key={target}
                      disabled={busy}
                      onClick={() => run("delegate", { target, report: pending.id })}
                    >
                      Ask as {names[target]}
                    </Button>
                  ))}
                </div>
              </div>
            )}
            {result === "denied" && (
              <p role="alert" className="bad">
                Approval denied for {delegate}. Both the person and the agent need approval rights.
              </p>
            )}
            {result === "approved" && (
              <p role="status" className="good">
                <IconCheck size={18} />
                Finance Agent approved on behalf of {delegate}.
              </p>
            )}
          </section>
          <aside>
            <h2>
              <IconShieldCheck />
              Access
            </h2>
            <p>Change permissions without redeploying.</p>
            {people.map((person) => (
              <div className="person" key={person}>
                <span className={"avatar " + person}>{names[person][0]}</span>
                {names[person]}
                <div className="select">
                  <select
                    aria-label={names[person] + " access"}
                    value={access[person]}
                    disabled={busy}
                    onChange={(event) => run("grant", { target: person, mode: event.target.value })}
                  >
                    {["editor", "viewer", "none"].map((mode) => (
                      <option key={mode} value={mode}>
                        {roles[mode]}
                      </option>
                    ))}
                  </select>
                  <IconChevronDown size={16} />
                </div>
              </div>
            ))}
            <div className="person">
              <span className="avatar">
                <IconRobot size={18} />
              </span>
              Finance Agent
              <label className="toggle">
                Approve
                <input
                  type="checkbox"
                  role="switch"
                  aria-label="Agent approval"
                  checked={access.agent === "approve"}
                  disabled={busy}
                  onChange={(event) =>
                    run("grant", { target: "agent", mode: event.target.checked ? "approve" : "disabled" })
                  }
                />
              </label>
            </div>
            <button className="sql" onClick={() => run("compare")} disabled={busy}>
              <IconDatabase size={18} />
              Compare SQL results
              <IconArrowRight size={17} />
            </button>
          </aside>
          <Activity events={events} />
        </div>
        <footer>
          <span>Next.js · PostgreSQL · Sample data · No AI model required</span>
          <details>
            <summary>Stop or reset</summary>
            <p>
              Pause with <code>npx goverun demo stop</code>. Erase only the demo with{" "}
              <code>npx goverun demo reset</code>.
            </p>
          </details>
        </footer>
      </main>
    </>
  )
}
