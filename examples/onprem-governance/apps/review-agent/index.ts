// Operator-owned Core adapter. The external harness receives only a normalized
// intent. Authority, record identifiers and tool results stay in Core.
import { createInterface } from "node:readline";

const send = (value: object) => process.stdout.write(JSON.stringify(value) + "\n");
const done = (id: string, response: string) => send({type: "agent_done", invoke_id: id, response, tokens: 0});
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

createInterface({input: process.stdin}).on("line", async (line) => {
  const m = JSON.parse(line);
  if (m.type === "discover") return send({type: "discover", protocol: 2});
  if (m.type === "agent_tool_result") {
    if (m.error) return done(m.invoke_id, "denied");
    if (m.call_id.startsWith("mcp-")) return done(m.invoke_id, m.result === "qualification" ? "qualification" : "invalid echo");
    return done(m.invoke_id, "reviewed");
  }
  if (m.type !== "agent_invoke") return;
  if (m.message === "local-mcp") return send({type:"agent_tool_call",invoke_id:m.invoke_id,call_id:"mcp-"+crypto.randomUUID(),tool_name:"fixture_echo",args:{marker:"qualification"}});
  const analyze = typeof m.message === "string" && m.message.startsWith("analyze ");
  const native = typeof m.message === "string" && m.message.startsWith("native-review ");
  const target = native ? m.message.slice(14) : analyze ? m.message.slice(8) : m.message;
  if (!uuid.test(target)) return done(m.invoke_id, "invalid note");
  try {
    const response = await fetch("http://@AGENT_SERVICE@:8081/step", {
      method: "POST", headers: {"Content-Type": "application/json"},
      body: JSON.stringify({intent: "review_expense"}), signal: AbortSignal.timeout(3000),
      redirect: "error",
    });
    await response.body?.cancel();
    if (response.status !== 204) return done(m.invoke_id, "unavailable");
    if (analyze) return done(m.invoke_id, "analysis-complete");
    if (native) return send({type: "agent_tool_call", invoke_id: m.invoke_id, call_id: crypto.randomUUID(),
      tool_name: "call_action", args: {app:"expenses",action:"review",input:{target,value:"Native-agent-reviewed"}}});
    send({type: "agent_tool_call", invoke_id: m.invoke_id, call_id: crypto.randomUUID(),
      tool_name: "mutate_data", args: {app: "expenses", entity: "notes", action: "update",
        id: m.message, data: {body: "Agent-reviewed"}}});
  } catch {
    done(m.invoke_id, "unavailable");
  }
});
