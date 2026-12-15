import http from "node:http";
import https from "node:https";
import { readFileSync } from "node:fs";

const agent = process.env.ROOTCX_DIRECT_URL && new https.Agent({
  ca: readFileSync("/direct/ca.crt"),
  cert: readFileSync("/direct/tls.crt"),
  key: readFileSync("/direct/tls.key"),
  keepAlive: true, maxSockets: 12, timeout: 6000,
});

function describe(token) {
  return new Promise((resolve, reject) => {
    const req = https.request(process.env.ROOTCX_DIRECT_URL + "/v1/tools/describe_app", {
      agent, method: "POST", headers: {authorization: "Bearer " + token},
      signal: AbortSignal.timeout(6000),
    }, async response => {
      try {
        let body = "";
        for await (const chunk of response) body += chunk;
        resolve({direct: response.statusCode, application: response.statusCode === 200 ? JSON.parse(body).app : null});
      } catch (error) { reject(error); }
    });
    req.on("error", reject);
    req.end();
  });
}
import { PrismaClient } from "@prisma/client";

const url = new URL(process.env.DATABASE_URL);
url.searchParams.set("connection_limit", process.env.ROOTCX_DEMO_POOL_SIZE ?? "1");
const prisma = new PrismaClient({datasourceUrl: url.href});
class Rollback extends Error {}

// Keep application sockets open longer than the Core's idle HTTP pool.
http.createServer({keepAliveTimeout: 15000}, async (req, res) => {
  let status = 200, result = {}, op;
  try {
    let source = "";
    for await (const chunk of req) source += chunk;
    const data = JSON.parse(source);
    op = data.op;
    const started = performance.now();
    let acquired;
    await prisma.$transaction(async tx => {
      acquired = performance.now();
      if (!["unbound", "unbound-write"].includes(op)) await tx.$queryRaw`SELECT pooled.bind(${req.headers['x-rootcx-ticket'] ?? data.ticket})`;
      [result] = await tx.$queryRaw`SELECT pg_backend_pid() AS pid, pg_current_xact_id()::text AS xid`;
      if (["list","unbound","direct"].includes(op)) {
        result.rows = (await tx.requisition.findMany({select:{reference:true}})).map(r => r.reference);
      } else if (op === "fault") {
        await tx.$queryRaw`SELECT 1 / 0`;
      } else {
        const updated = await tx.requisition.updateMany({where:{id:data.target}, data:{status:data.value}});
        result.changed = updated.count;
        if (op === "rollback") throw new Rollback();
      }
    }, {maxWait:30000, timeout:10000});
    if (op === "direct") {
      const finished = performance.now();
      Object.assign(result, await describe(req.headers["x-rootcx-delegation"]));
      result.acquireMs = acquired - started;
      result.ormMs = finished - started;
      result.serviceMs = performance.now() - finished;
    }
  } catch (error) {
    if (op === "fault" && error.meta?.code === "22012") status = 409;
    else if (!(error instanceof Rollback)) {
      console.error("ORM error", error.code, error.meta?.code);
      status = 503;
    }
  }
  res.writeHead(status, {"Content-Type":"application/json"});
  res.end(JSON.stringify(result));
}).listen(8080, "127.0.0.1");
