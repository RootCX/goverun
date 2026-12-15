"""One real role withdrawal, one in-flight write, and a fresh ORM read after it."""
import json
import selectors
import subprocess
from contextlib import contextmanager


# Keep the server transaction open across the Core API call. SQLAlchemy must report
# the disconnect before the transaction can commit any work from the previous grant.
_OPEN_TRANSACTION = """
import json, os, sys
from sqlalchemy import create_engine, text
from sqlalchemy.exc import DBAPIError
engine = create_engine(os.environ["DATABASE_URL"], connect_args={"connect_timeout":5})
schema = os.environ.get("ROOTCX_APP_ID", "expenses")
if schema not in {"expenses","travel_ledger"}: raise ValueError("unexpected test schema")
with engine.connect() as db:
    rights = db.execute(text("SELECT has_database_privilege(session_user, 'rootcx', 'CONNECT'), "
                             "has_server_privilege(session_user, 'core_data', 'USAGE')")).one()
    if tuple(rights) != (False, False):
        raise RuntimeError("The application login can enter Core or administer its FDW mapping")
    changed = db.execute(text(f"UPDATE {schema}.notes SET body='pending' RETURNING note_no")).scalars().all()
    print(json.dumps(changed), flush=True)
    command = sys.stdin.readline().strip()
    if command not in ("commit", "commit-and-close"): sys.exit(2)
    try:
        db.commit()
    except DBAPIError as e:
        print(json.dumps({"disconnected": e.connection_invalidated, "sqlstate": e.orig.pgcode}), flush=True)
    else:
        print(json.dumps({"committed": True}), flush=True)
if command == "commit-and-close": sys.exit(0)
with engine.connect() as db:
    print(json.dumps(db.execute(text(f"SELECT note_no FROM {schema}.notes")).scalars().all()), flush=True)
"""


_PEER_TRANSACTION = """
import json, sys
from sqlalchemy import create_engine, text
engine = create_engine("postgresql+psycopg2://app@127.0.0.1:15432/notes?sslmode=disable&connect_timeout=5")
with engine.begin() as db:
    query = text("SELECT pg_backend_pid(), note_no FROM expenses.notes")
    for step in range(2):
        print(json.dumps(list(db.execute(query).one())), flush=True)
        if step == 0 and sys.stdin.readline().strip() != "read": sys.exit(2)
"""


@contextmanager
def connection(kubectl, actor, program, *, deployment="notes"):
    cmd = kubectl + ["exec", "-i", "deploy/" + deployment + "-" + actor, "-c", "app", "--",
                     "python3", "-u", "-c", program]
    process = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0)
    try:
        yield process
    finally:
        process.stdin.close()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
        process.stdout.close()


def receive(process, timeout=25):
    with selectors.DefaultSelector() as selector:
        selector.register(process.stdout, selectors.EVENT_READ)
        if not selector.select(timeout=timeout):
            raise TimeoutError("ORM client did not report its transaction state")
    line = process.stdout.readline()
    if not line:
        raise RuntimeError("ORM client exited before reporting its transaction state")
    return json.loads(line)


def verify_revocation(tenant):
    admin = tenant.operator_token()
    lea = tenant.invite("lea", admin)
    assignment = {"userId": lea["user"]["id"], "role": "expenses-reviewer"}
    canonical = "/api/v1/apps/expenses/collections/notes"
    before = tenant.api(canonical, token=lea["accessToken"])
    if [row["note_no"] for row in before] != ["1"]:
        raise RuntimeError("HTTP and native SQL must see Léa's note before revocation")
    with connection(tenant.kubectl, "lea", _OPEN_TRANSACTION) as client, connection(
        tenant.kubectl, "paul", _PEER_TRANSACTION
    ) as peer:
        peer_before = receive(peer)
        if peer_before[1] != "2":
            raise RuntimeError("Expected Paul's own row on the independent connection")
        if receive(client) != ["1"]:
            raise RuntimeError("Expected one pending ORM update to Léa's own note")
        tenant.api("/api/v1/roles/revoke", assignment, admin)
        try:
            client.stdin.write(b"commit\n")
            if receive(client).get("disconnected") is not True or receive(client) != []:
                raise RuntimeError("Revocation allowed the pending commit or a fresh ORM read")
            if client.wait(timeout=10) != 0:
                raise RuntimeError("ORM client failed after checking revocation")
            peer.stdin.write(b"read\n")
            if receive(peer) != peer_before or peer.wait(timeout=10) != 0:
                raise RuntimeError("Paul's active transaction changed during Léa's revocation")
            if tenant.api(canonical, token=lea["accessToken"]) != []:
                raise RuntimeError("The Core HTTP row remained visible after withdrawal")
            rows = tenant.api(canonical, token=admin)
            if any(row["body"] == "pending" for row in rows):
                raise RuntimeError("The revoked write reached Core's canonical table")
        finally:
            tenant.api("/api/v1/roles/assign", assignment, admin)
    if [row["note_no"] for row in tenant.api(canonical, token=lea["accessToken"])] != ["1"]:
        raise RuntimeError("Restored grant did not restore Léa's Core row")
