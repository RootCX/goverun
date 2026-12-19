"""Disposable SQLAlchemy shop. Adversarial operations belong only in this test image."""
import json
import os
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from sqlalchemy import (Boolean, Column, DateTime, Enum, Float, ForeignKey, Integer, MetaData, String,
                        create_engine, delete, func, insert, select, text, update)
from sqlalchemy.exc import DBAPIError
from sqlalchemy.orm import Session, declarative_base

schema = os.environ.get("GOVERUN_APP", "shop")
Base = declarative_base(metadata=MetaData(schema=schema))
engine = create_engine(os.environ["DATABASE_URL"], pool_size=8, max_overflow=0,
                       isolation_level="READ COMMITTED", hide_parameters=True)


class Product(Base):
    __tablename__ = "product_information"
    id = Column(Integer, primary_key=True)
    product_name = Column(String(250), nullable=False)
    product_info = Column(String(550), nullable=False)
    product_category = Column(String(250), nullable=False)
    product_img_url = Column(String(500), nullable=False)
    discount_product_price = Column(Float)
    mrp_product_price = Column(Float)


class Customer(Base):
    __tablename__ = "users"
    id = Column(Integer, primary_key=True)
    email = Column(String(100), unique=True, nullable=False)
    name = Column(String(100), nullable=False)
    password = Column(String(255), nullable=False)
    created_at = Column(DateTime(timezone=True), nullable=False)
    is_oauth_user = Column(Boolean, nullable=False)


class Cart(Base):
    __tablename__ = "cart"
    id = Column(Integer, primary_key=True)
    customer_id = Column(ForeignKey(Customer.id), nullable=False)
    product_id = Column(ForeignKey(Product.id), nullable=False)
    quantity = Column(Integer, nullable=False)


class Order(Base):
    __tablename__ = "orders"
    id = Column(Integer, primary_key=True)
    customer_id = Column(ForeignKey(Customer.id), nullable=False)
    status = Column(Enum("PLACED", "PROCESSING", "SHIPPED", "DELIVERED",
                         name="orderstatus", schema=schema), nullable=False)
    payment_id = Column(String(100), nullable=False)
    order_date = Column(String(100), nullable=False)
    order_total_price = Column(Float, nullable=False)


class Item(Base):
    __tablename__ = "order_item"
    id = Column(Integer, primary_key=True)
    order_id = Column(ForeignKey(Order.id), nullable=False)
    product_id = Column(ForeignKey(Product.id), nullable=False)
    quantity = Column(Integer, nullable=False)
    price = Column(Float, nullable=False)


class Address(Base):
    __tablename__ = "shipping_detail"
    id = Column(Integer, primary_key=True)
    customer_id = Column(ForeignKey(Customer.id), nullable=False)
    First_Name = Column(String(100), nullable=False)
    Last_Name = Column(String(100), nullable=False)
    Email = Column(String(100), nullable=False)
    Shipping_Address = Column(String(500), nullable=False)
    City = Column(String(100), nullable=False)
    State = Column(String(100), nullable=False)
    Pin_Code = Column(Integer, nullable=False)


class Wishlist(Base):
    __tablename__ = "user_wishlist"
    id = Column(Integer, primary_key=True)
    customer_id = Column(ForeignKey(Customer.id), nullable=False)
    product_id = Column(ForeignKey(Product.id), nullable=False)
    in_wishlist = Column(Boolean, nullable=False)


def submit(db, owner):
    db.execute(insert(Cart).values(customer_id=owner, product_id=1, quantity=1))
    oid = db.scalar(insert(Order).values(customer_id=owner, status="PLACED", payment_id="fixture",
                                         order_date="2026-01-01", order_total_price=10).returning(Order.id))
    db.execute(insert(Item).values(order_id=oid, product_id=1, quantity=1, price=10))
    db.execute(insert(Address).values(customer_id=owner, First_Name=f"Customer {owner}",
                                      Last_Name="Example", Email=f"customer{owner}@example.test",
                                      Shipping_Address="Fixture Lane", City="Test", State="XX", Pin_Code=1000))
    db.execute(insert(Wishlist).values(customer_id=owner, product_id=2, in_wishlist=True))


def handle(db, data, ticket):
    op = data["op"]
    if op == "unbound":
        pid = db.scalar(text("SELECT pg_backend_pid()"))
    else:
        pid = db.scalar(text("SELECT pooled.bind(:ticket)"), {"ticket": ticket})
    if op == "spoof":
        db.execute(text("SELECT set_config('rootcx.user_id',:target,true)"), {"target":data["target"]})
    if op == "rebind":
        db.execute(text("SELECT pooled.bind(:ticket)"), {"ticket": ticket})
    owner = db.scalar(text("SELECT rootcx_system.orm_customer_id(:app)"), {"app": schema})
    if op == "create":
        if owner is None:
            raise PermissionError
        submit(db, owner)
    elif op == "wrong":
        db.execute(insert(Cart).values(customer_id=data["target"], product_id=1, quantity=1))
    elif op == "link":
        db.execute(insert(Item).values(order_id=data["target"], product_id=1, quantity=1, price=10))
    elif op == "statement":
        db.execute(text("SELECT balance FROM shop.statements"))
    elif op == "secret":
        db.execute(select(Customer.password))
    elif op == "catalog":
        db.execute(update(Product).values(product_name="changed"))
    elif op == "rollback":
        db.execute(insert(Cart).values(customer_id=owner, product_id=2, quantity=1))
        raise InterruptedError
    elif op == "cross":
        return {"changed": db.execute(update(Cart).where(Cart.customer_id == data["target"]).values(quantity=2)).rowcount}
    elif op == "delete":
        return {"changed": db.execute(delete(Cart)).rowcount}
    elif op not in ("read", "unbound", "spoof", "rebind"):
        raise ValueError
    # Deliberately omit all owner filters to exercise database enforcement.
    fields = {"products":Product.id, "users":Customer.id, "cart":Cart.customer_id,
              "orders":Order.customer_id, "items":Item.order_id, "shipping":Address.customer_id,
              "wishlist":Wishlist.customer_id, "orderIds":Order.id, "statuses":Order.status, "names":Address.First_Name}
    projections = [select(func.array_agg(field)).scalar_subquery().label(name) for name, field in fields.items()]
    row = db.execute(select(*projections)).mappings().one()
    return {"pid":pid, "customer":owner, **{k:sorted(v or []) for k,v in row.items()}}


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        try:
            ticket = self.headers.get("X-Goverun-Ticket") or self.headers.get("X-RootCX-Ticket")
            if not ticket:
                raise PermissionError
            data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            with Session(engine) as db, db.begin():
                result = handle(db, data, ticket)
            status = 200
        except DBAPIError as e:
            result = {"code": e.orig.pgcode}
            status = {"42501": 403, "23503": 409}.get(e.orig.pgcode, 500)
        except InterruptedError:
            status, result = 409, {}
        except PermissionError:
            status, result = 403, {}
        except (KeyError, ValueError):
            status, result = 400, {}
        body = json.dumps(result).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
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
