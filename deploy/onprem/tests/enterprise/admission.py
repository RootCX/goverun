"""Verify bounded admission on one Core using the synthetic read-only fixture."""

import json
import sys
from pathlib import Path
from profile import Profile
from uuid import UUID, uuid4

from verify import TENANTS

DRIVER = r"""
import asyncio, json, sys
from uuid import UUID

token, size = json.load(sys.stdin)
body = json.dumps({"op":"direct","pause":1}).encode()

async def read(sock):
    reader, writer = sock
    try:
        headers = ("POST /api/v1/native/pooled/expenses/services HTTP/1.0\r\n"
                   f"Authorization: Bearer {token}\r\nContent-Type: application/json\r\n"
                   f"Content-Length: {len(body)}\r\n\r\n")
        writer.write(headers.encode() + body)
        await writer.drain()
        head, data = (await asyncio.wait_for(reader.read(), 30)).split(b"\r\n\r\n", 1)
        status = int(head.split()[1])
        result = json.loads(data)
        if status == 200:
            assert result["rows"] == [] and result["direct"] == 200 and result["application"] == "expenses"
        else:
            assert status == 503 and result == {"error":"application ingress busy"}, status
        trace = next(h.split(b":",1)[1].strip().decode() for h in head.splitlines()
                     if h.lower().startswith(b"x-rootcx-trace:"))
        return [str(UUID(trace)), status]
    finally:
        writer.close()

async def main():
    conns = await asyncio.gather(*(asyncio.open_connection("127.0.0.1",9100) for _ in range(size)))
    return await asyncio.gather(*(read(conn) for conn in conns))

print(json.dumps(asyncio.run(main())))
"""

state = Path(sys.argv[1])
p = Profile(state, TENANTS[0])
operator = p.t.operator_token()
caller = p.t.invite("queue-" + uuid4().hex[:8], operator)
actor = UUID(caller["user"]["id"])
for role in ("pooled-expenses-own", "direct-reader"):
    p.t.api("/api/v1/roles/assign", {"userId": str(actor), "role": role}, operator)

size = 280
responses = json.loads(
    p.run(
        "exec",
        "-i",
        "deploy/core",
        "-c",
        "sql-gateway",
        "--",
        "python3",
        "-B",
        "-c",
        DRIVER,
        body=json.dumps([caller["accessToken"], size]),
    )
)
assert len(responses) == len(dict(responses)) == size
expected = ",".join(f"('{UUID(trace)}'::uuid,{int(status)})" for trace, status in responses)
rows = p.t.sql(f"""
    WITH expected(trace,code) AS (VALUES {expected})
    SELECT count(*), count(*) FILTER(WHERE e.code=503 AND a.installation IS NULL AND c.trace IS NULL),
           count(*) FILTER(WHERE e.code=200 AND a.installation IS NOT NULL AND c.status=200 AND c.actor=a.actor)
    FROM expected e JOIN pooled.http_audit a ON a.trace=e.trace AND a.status=e.code
    LEFT JOIN pooled.http_audit c ON c.parent_trace=a.trace
    WHERE a.actor='{actor}' AND a.finished_at IS NOT NULL
""")
matched, busy, allowed = map(int, rows.split("|"))
assert matched == busy + allowed == size and busy and allowed, rows
result = {
    "one_core": True,
    "requests": size,
    "audit_matched": matched,
    "successful_reads": allowed,
    "busy_before_ticket": busy,
    "unexpected_results": 0,
}
(state / "admission.json").write_text(json.dumps(result, indent=2))
