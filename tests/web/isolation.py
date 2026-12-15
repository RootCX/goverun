"""Runs only inside the local fixture container."""
import os
import socket
import psycopg2

for name, port in [("postgres", 5432), ("web-tasks", 8080), ("sql-tasks", 6432),
                   ("core", 9100), ("core", 9101)]:
    try:
        conn = socket.create_connection((name, port), timeout=1)
    except OSError:
        continue
    conn.close()
    raise AssertionError(f"Unexpected access to {name}:{port}")
with psycopg2.connect(os.environ["DATABASE_URL"]) as db:
    with db.cursor() as cur:
        cur.execute("select id from probe.tasks")
        assert not cur.fetchall()
        cur.execute("select has_schema_privilege('tasks','USAGE')")
        assert not cur.fetchone()[0]
        cur.execute("select current_user")
        assert cur.fetchone()[0] == "pool_probe"
print("Isolation passed. No database, other app or Core listener reachable directly. No rows before bind.")
