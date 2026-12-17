"""Expense workload with user-owned receipts. No query filters by logged-in subject."""
import json
import os
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from uuid import UUID

from sqlalchemy import (BigInteger, Boolean, Column, ForeignKey, Index, Integer, Numeric,
                        String, Text, Uuid, create_engine, func, insert, select, text, update)
from sqlalchemy.exc import DBAPIError
from sqlalchemy.orm import Session, declarative_base

Base = declarative_base()
engine = create_engine(os.environ["DATABASE_URL"], pool_size=8, max_overflow=0)


class Expense(Base):
    __tablename__ = "expenses"
    __table_args__ = (Index("by_owner", "owner_id", "reference", unique=True), {"schema": "claims"})
    id = Column(Uuid, primary_key=True, server_default=func.gen_random_uuid())
    owner_id = Column(Uuid, nullable=False)
    reference = Column(String(96), nullable=False)
    status = Column(Text)
    amount = Column(Numeric(10, 2))
    tenant = Column(Text)


class Receipt(Base):
    __tablename__ = "receipts"
    __table_args__ = {"schema": "claims"}
    id = Column(BigInteger, primary_key=True)
    owner_id = Column(Uuid, nullable=False)
    expense_id = Column(Uuid, ForeignKey("claims.expenses.id"), index=True, nullable=False)
    pages = Column(Integer)
    signed = Column(Boolean, server_default=text("false"), nullable=False)


def handle(db, data, headers):
    op = data["op"]
    owner = UUID(headers["X-Goverun-User"])
    if op != "unbound":
        pid = db.scalar(text("select pooled.bind(:ticket)"), {"ticket": headers["X-Goverun-Ticket"]})
    else:
        pid = db.scalar(text("select pg_backend_pid()"))
    if op == "secret":
        db.execute(select(Expense.tenant))
    if op == "cross":
        updated = db.execute(update(Expense).where(Expense.owner_id == UUID(data["target"])).values(status="changed"))
        return {"changed": updated.rowcount}
    if op in ("create", "wrong", "rollback"):
        db.execute(insert(Expense).values(owner_id=UUID(data["target"]) if "target" in data else owner,
                                         reference=f"new-{owner}"))
        if op == "rollback":
            raise InterruptedError()
    if op == "link":
        db.execute(insert(Receipt).values(owner_id=owner, expense_id=UUID(data["target"])))
    if op == "spoof":
        db.execute(text("select set_config('rootcx.user_id',:subject,true)"), {"subject": data["target"]})
    if op == "private":
        db.execute(text("select unpublished from claims.expenses"))
    if op == "alter":
        db.execute(text("alter table claims.expenses add column forbidden text"))
    if op == "foreign":
        db.execute(text("select owner_id from support.tickets"))
    if op == "rebind":
        db.execute(text("select pooled.bind(:ticket)"), {"ticket": headers["X-Goverun-Ticket"]})
    return {"pid": pid, "owners": [str(v) for v in db.scalars(select(Expense.owner_id))]}


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        try:
            data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            with Session(engine) as db, db.begin():
                result = handle(db, data, self.headers)
            status = 200
        except DBAPIError as e:
            result = {"code": e.orig.pgcode}
            status = {"42501": 403, "23503": 409}.get(e.orig.pgcode, 500)
        except InterruptedError:
            status, result = 409, {}
        body = json.dumps(result).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


if __name__ == "__main__":
    if sys.argv[1:] == ["migrate"] and not os.getenv("GOVERUN_APP"):
        Base.metadata.create_all(engine)
    else:
        class Server(ThreadingHTTPServer):
            request_queue_size = 256
        Server(("0.0.0.0", 8080), Handler).serve_forever()
