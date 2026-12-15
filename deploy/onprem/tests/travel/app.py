"""Independent fourth application used by the on-prem release qualification."""
import json
from http.server import BaseHTTPRequestHandler
from uuid import UUID
from sqlalchemy import delete, insert, select, text, update
from sqlalchemy.exc import DBAPIError
from sqlalchemy.orm import Session
from client import ExpensesServer, Note, engine


class Travel(BaseHTTPRequestHandler):
    def log_message(self,*_): pass

    def do_POST(self):
        ticket=self.headers.get("X-RootCX-Ticket")
        data=json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        status=200
        try:
            with Session(engine) as db,db.begin():
                db.execute(text("SELECT pooled.bind(:ticket)"),{"ticket":ticket})
                op=data["op"]
                if op=="list": reply={"rows":list(db.scalars(select(Note.note_no)))}
                elif op=="create":
                    rid=db.execute(insert(Note).values(owner_id=UUID(data["owner"]),note_no=data["reference"],
                        tenant="travel",body="submitted").returning(Note.id)).scalar_one()
                    reply={"id":str(rid)}
                elif op=="remove":
                    reply={"changed":db.execute(delete(Note).where(Note.id==UUID(data["target"]))).rowcount}
                elif op=="write":
                    reply={"changed":db.execute(update(Note).where(Note.id==UUID(data["target"])).values(body=data["value"])).rowcount}
                else: status,reply=400,{}
        except DBAPIError as e:
            if getattr(e.orig,"pgcode",None)!="42501": raise
            status,reply=403,{"denied":True}
        body=json.dumps(reply).encode()
        self.send_response(status);self.send_header("Content-Length",str(len(body)));self.end_headers();self.wfile.write(body)


ExpensesServer(("127.0.0.1",8080),Travel).serve_forever()
