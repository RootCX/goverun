import os
import re
from decimal import Decimal
from uuid import UUID

from flask import Flask, abort, render_template, request
from sqlalchemy import Column, Numeric, Text, Uuid, create_engine, func, insert, select, text
from sqlalchemy.exc import DBAPIError
from sqlalchemy.orm import Session, declarative_base

app = Flask(__name__, template_folder=".", static_folder=None)
app.config["MAX_CONTENT_LENGTH"] = 4096
engine = create_engine(os.environ["DATABASE_URL"], pool_pre_ping=True)
Base = declarative_base()


class Expense(Base):
    __tablename__ = "expenses"
    __table_args__ = {"schema": os.environ["GOVERUN_APP"]}
    id = Column(Uuid, primary_key=True, server_default=func.gen_random_uuid())
    employee_id = Column(Uuid)
    description = Column(Text)
    amount = Column(Numeric(10, 2))


@app.route("/", methods=["GET", "POST"])
def expenses():
    ticket = request.headers.get("X-Goverun-Ticket")
    if not ticket:
        abort(403)
    if request.method == "POST":
        description = request.form.get("description", "").strip()
        amount = request.form.get("amount", "")
        if not 1 <= len(description) <= 100 or not re.fullmatch(r"[0-9]{1,8}(\.[0-9]{1,2})?", amount):
            abort(400)
        amount = Decimal(amount)
        if amount <= 0:
            abort(400)

    try:
        with Session(engine) as db, db.begin():
            db.execute(text("SELECT pooled.bind(:ticket)"), {"ticket": ticket})
            if request.method == "POST":
                db.execute(insert(Expense).values(
                    employee_id=UUID(request.headers["X-Goverun-User"]),
                    description=description, amount=amount,
                ).returning(Expense.id))
                return "", 201
            # PostgreSQL applies the signed-in employee's row policy.
            rows = db.execute(select(Expense.description, Expense.amount).order_by(Expense.description)).all()
    except DBAPIError as error:
        abort(403 if getattr(error.orig, "pgcode", None) == "42501" else 503)

    return render_template("index.html", email=request.headers["X-Goverun-Email"], rows=rows), {
        "Cache-Control": "no-store",
    }
