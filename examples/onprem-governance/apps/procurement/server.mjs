import http from "node:http";
import { PrismaClient } from "@prisma/client";

const poolSize = 3;
const url = new URL(process.env.DATABASE_URL);
url.searchParams.set("connection_limit", String(poolSize));
const prisma = new PrismaClient({datasourceUrl: url.href});

async function listRequests() {
  // A role withdrawal closes existing sessions. Only repeat this read when
  // Prisma reports a closed socket, at most once per slot in the old pool.
  for (let discarded = 0; ; discarded++) {
    try {
      return await prisma.requisition.findMany({
        select: {reference: true, tenant: true, status: true}, orderBy: {reference: "asc"}
      });
    } catch (error) {
      if (error.code !== "P1017" || discarded === poolSize) throw error;
    }
  }
}

const server = http.createServer(async (req, res) => {
  let status = 200;
  let body;
  try {
    if (req.method === "GET" && req.url === "/requests") {
      body = await listRequests();
    } else if (req.method === "GET" && req.url === "/shared-notes") {
      const shared = await fetch("http://127.0.0.1:15433/apps/expenses/collections/notes", {
        signal: AbortSignal.timeout(7000), redirect: "error"
      });
      status = shared.status;
      body = await shared.json();
    } else if (req.method === "POST" && req.url === "/receive") {
      const result = await prisma.requisition.updateMany({
        where: {status: "Ordered"}, data: {status: "Received"}
      });
      body = {changed: result.count};
    } else {
      status = 404;
      body = {error: "Use GET /requests or POST /receive"};
    }
  } catch (error) {
    console.error("Procurement operation failed", error.code ?? error.name);
    status = 503;
    body = {error: "Database operation failed"};
  }
  res.writeHead(status, {"Content-Type": "application/json"});
  res.end(JSON.stringify(body));
});
server.listen(8080, "127.0.0.1");
