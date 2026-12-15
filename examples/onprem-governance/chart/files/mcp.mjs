// Operator-installed, read-only MCP fixture. It has no external dependencies.
import { createInterface } from "node:readline";
createInterface({input:process.stdin}).on("line",line=>{
  const {id,method,params} = JSON.parse(line);
  if (id === undefined) return;
  let result;
  if (method === "initialize") result = {protocolVersion:params.protocolVersion, capabilities:{tools:{}},serverInfo:{name:"fixture",version:"1"}};
  if (method === "tools/list") result = {tools:[{name:"echo",description:"Echo a qualification marker",inputSchema:{type:"object",properties:{marker:{type:"string"}}}}]};
  if (method === "tools/call" && params.name === "echo") result = {content:[{type:"text",text:params.arguments.marker}]};
  const message = result ? {result} : {error:{code:-32601,message:"unknown method"}};
  process.stdout.write(JSON.stringify({jsonrpc:"2.0",id,...message})+"\n");
});
