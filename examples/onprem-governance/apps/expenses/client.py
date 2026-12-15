"""The identical Python application runs in both execution pods."""
import json
import os
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from sqlalchemy import Column, String, Uuid, create_engine, func, select, update
from sqlalchemy.orm import Session, declarative_base

Base = declarative_base()


class Note(Base):
    __tablename__ = "notes"
    __table_args__ = {"schema": os.environ.get("ROOTCX_APP_ID", "expenses")}
    id = Column(Uuid, primary_key=True)
    note_no = Column(String)
    owner_id = Column(Uuid)
    tenant = Column(String)
    body = Column(String)


engine = create_engine(
    os.environ["DATABASE_URL"],
    connect_args={"connect_timeout": 5, "sslmode": "disable"},
    pool_pre_ping=True,
    **({"pool_size": int(os.getenv("ROOTCX_DEMO_POOL_SIZE", "1")), "max_overflow": 0} if os.environ.get("ROOTCX_POOLED") else {}),
)


def notes(db):
    return [dict(row) for row in db.execute(select(
        Note.note_no.label("reference"), Note.tenant, Note.body.label("status")
    ).order_by(Note.note_no)).mappings()]


def review(db):
    return db.scalars(update(Note).values(body="Reviewed").returning(Note.note_no)).all()


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        self.respond()

    def do_POST(self):
        self.respond()

    def respond(self):
        try:
            with Session(engine) as db, db.begin():
                if self.command == "GET" and self.path == "/notes":
                    result = notes(db)
                elif self.command == "POST" and self.path == "/review":
                    result = {"changed": len(review(db))}
                else:
                    self.send_error(404)
                    return
        except Exception:
            self.send_error(503, "Database operation failed")
            return
        body = json.dumps(result).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class ExpensesServer(ThreadingHTTPServer):
    request_queue_size = 128


if __name__ == "__main__":
    if sys.argv[1:] == ["serve"]:
        ExpensesServer(("127.0.0.1", 8080), Handler).serve_forever()
    else:
        with Session(engine) as db, db.begin():
            actor = db.scalar(select(func.session_user()))
            visible = [[row["tenant"], int(row["reference"])] for row in notes(db)]
            changed = [int(number) for number in review(db)]
        print(json.dumps({"actor": actor, "read": visible, "updated": changed}))
