"""Run 'python app.py migrate' against development PostgreSQL only."""
import json
import os
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from uuid import UUID

from sqlalchemy import Column, Text, Uuid, create_engine, func, insert, select, text, update
from sqlalchemy.exc import DBAPIError
from sqlalchemy.orm import Session, declarative_base

Base = declarative_base()
engine = create_engine(os.environ["DATABASE_URL"], pool_size=8, max_overflow=0, pool_pre_ping=True)


class Expense(Base):
    __tablename__ = "expenses"
    __table_args__ = {"schema": os.environ.get("GOVERUN_APP", "public")}
    id = Column(Uuid, primary_key=True, server_default=func.gen_random_uuid())
    employee_id = Column(Uuid, nullable=False)
    title = Column(Text, nullable=False)
    internal_note = Column(Text)


def handle(db, data, actor):
    if data["op"] == "list":
        # No employee predicate. The database enforces row policies.
        return {"rows": list(db.scalars(select(Expense.title).order_by(Expense.title)))}
    if data["op"] == "create":
        key = db.scalar(insert(Expense).values(employee_id=UUID(actor), title=data["title"]).returning(Expense.id))
        return {"id": str(key)}
    if data["op"] == "rename":
        changed = db.execute(update(Expense).where(Expense.id == UUID(data["id"])).values(title=data["title"]))
        return {"changed": changed.rowcount}
    raise ValueError()


class Expenses(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        self.respond({"op": "list"})

    def do_POST(self):
        try:
            length = int(self.headers["Content-Length"])
            if not 0 < length <= 8192:
                raise ValueError()
            data = json.loads(self.rfile.read(length))
            if not isinstance(data, dict):
                raise ValueError()
        except (ValueError, TypeError):
            return self.send_error(400)
        self.respond(data)

    def respond(self, data):
        ticket = self.headers.get("X-Goverun-Ticket") or self.headers.get("X-RootCX-Ticket")
        if not ticket:
            return self.send_error(403)
        try:
            with Session(engine) as db, db.begin():
                db.execute(text("SELECT pooled.bind(:ticket)"), {"ticket": ticket})
                actor = db.scalar(text("SELECT current_setting('rootcx.user_id')"))
                result = handle(db, data, actor)
            status = 200
        except DBAPIError as e:
            status = 403 if getattr(e.orig, "pgcode", None) == "42501" else 503
            result = {"error": "request failed"}
        except (ValueError, TypeError, KeyError, AttributeError):
            status, result = 400, {"error": "invalid request"}
        body = json.dumps(result).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)


if __name__ == "__main__":
    if sys.argv[1:] == ["migrate"]:
        if os.environ.get("GOVERUN_APP"):
            raise SystemExit("Use your development database for migrations.")
        Base.metadata.create_all(engine)
    else:
        ThreadingHTTPServer(("0.0.0.0", 8080), Expenses).serve_forever()
