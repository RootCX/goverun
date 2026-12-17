// A deterministic agent using Core's worker protocol. No model or external API.
import { createInterface } from "node:readline"

const send = (value: object) => process.stdout.write(JSON.stringify(value) + "\n")

createInterface({ input: process.stdin }).on("line", (line) => {
  const { type, invoke_id, message, error } = JSON.parse(line)
  if (type === "discover") return send({ type, protocol: 2 })
  if (type === "agent_tool_result") {
    const response = error ? "failed" : "approved"
    return send({ type: "agent_done", invoke_id, response, tokens: 0 })
  }
  if (type !== "agent_invoke") return
  const [report_id, owner_id] = message.split(" ")
  send({
    type: "agent_tool_call",
    invoke_id,
    call_id: crypto.randomUUID(),
    tool_name: "mutate_data",
    args: { app: "expenses", entity: "approvals", action: "create", data: { report_id, owner_id } },
  })
})
