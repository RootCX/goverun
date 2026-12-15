import json
import hashlib
import http.client
import os
import queue
import ssl
import time
from urllib.parse import urlsplit
from uuid import UUID
from http.server import BaseHTTPRequestHandler
from sqlalchemy import select, text, update
from sqlalchemy.exc import DataError
from sqlalchemy.orm import Session
from client import ExpensesServer, Note, engine


connections = queue.LifoQueue(12)
if os.getenv("ROOTCX_DIRECT_URL"):
    endpoint = urlsplit(os.environ["ROOTCX_DIRECT_URL"])
    context = ssl.create_default_context(cafile="/direct/ca.crt")
    context.load_cert_chain("/direct/tls.crt", "/direct/tls.key")
    for _ in range(connections.maxsize):
        connections.put((0, http.client.HTTPSConnection(endpoint.hostname, endpoint.port, context=context, timeout=6)))


def call_service(token, data):
    op = data["op"]
    routes = {
        "direct": "/tools/describe_app", "otherTool": "/tools/list_actions",
        "agent": "/agents/assistant", "file": "/files/" + data.get("fileId", ""),
        "workflow": "/workflows/" + data.get("workflowId", ""),
    }
    opened, conn = connections.get(timeout=5)
    if time.monotonic() - opened > 8:
        conn.close()
        opened = time.monotonic()
    try:
        body = json.dumps({"message": data["message"]}) if op == "agent" else None
        conn.request("GET" if op == "file" else "POST", "/v1" + routes[op], body,
                     {"Authorization": "Bearer " + token})
        response = conn.getresponse()
        payload = response.read()
        result = {"direct": response.status}
        if response.status == 200 and op == "file":
            result["sha256"] = hashlib.sha256(payload).hexdigest()
        elif response.status in (200, 202):
            value = json.loads(payload)
            if op == "direct":
                result["application"] = value["app"]
            else:
                result["service"] = value
        return result
    except Exception:
        conn.close()
        raise
    finally:
        connections.put((opened, conn))


class Handler(BaseHTTPRequestHandler):
    # Reuse the mTLS ingress connection. Identity is still read per request.
    protocol_version = "HTTP/1.1"
    timeout = 15

    def log_message(self, *_):
        pass

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        op = data["op"]
        status, result = 200, {}
        try:
            token = self.headers.get("X-RootCX-Delegation")
            if op in ("agent", "file", "workflow", "otherTool"):
                result = call_service(token or "", data)
                if data.get("repeat") is True:
                    result["retry"] = call_service(token or "", data)
                return self.respond(status, result)
            started = time.monotonic()
            with Session(engine) as db:
                if op == "direct":
                    db.connection()
                    acquired = time.monotonic()
                if op not in ("unbound", "unbound-write"):
                    db.execute(text("SELECT pooled.bind(:ticket)"), {"ticket": self.headers.get("X-RootCX-Ticket") or data["ticket"]})
                pid, xid = db.execute(text("SELECT pg_backend_pid(), pg_current_xact_id()::text")).one()
                result = {"pid": pid, "xid": xid}
                if op in ("list", "unbound", "direct"):
                    result["rows"] = list(db.scalars(select(Note.note_no)))
                elif op == "fault":
                    db.execute(text("SELECT 1 / 0"))
                else:
                    result["changed"] = db.execute(update(Note).where(Note.id == UUID(data["target"]))
                        .values(body=data["value"])).rowcount
                if op == "rollback":
                    db.rollback()
                else:
                    db.commit()
            if op == "direct":
                if data.get("pause"):
                    time.sleep(min(float(data["pause"]), 7.1))
                finished = time.monotonic()
                result.update(call_service(token or "", data))
                result.update(acquireMs=(acquired-started)*1000, ormMs=(finished-started)*1000,
                              serviceMs=(time.monotonic()-finished)*1000)
        except DataError as exc:
            if op != "fault" or exc.orig.pgcode != "22012":
                raise
            status = 409
        except Exception as exc:
            print("ORM error:", type(exc).__name__, getattr(getattr(exc, "orig", None), "pgcode", ""), flush=True)
            status = 503
        self.respond(status, result)

    def respond(self, status, result):
        body = json.dumps(result).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


ExpensesServer(("127.0.0.1", 8080), Handler).serve_forever()
