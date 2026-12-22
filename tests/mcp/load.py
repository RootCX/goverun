"""Exercise independent native accounts, one grant per person, two Core replicas."""

import concurrent.futures
import json
import math
import statistics
import threading
import time
import uuid

from client import Client


def parallel(count, worker, concurrency):
    with concurrent.futures.ThreadPoolExecutor(max_workers=concurrency) as executor:
        return list(executor.map(worker, range(count)))


def provision(origin, admin, count, sql):
    def invite(i):
        return admin.invite(origin, f"employee{i}@example.test")

    people = parallel(count, invite, 3)
    fixture = []
    for i, p in enumerate(people):
        uid = uuid.UUID(p.id)
        fixture.append(
            f"INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES ('{uid}','mcp_expenses_reader');"
        )
        if i % 2:
            fixture.append(
                f"INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES ('{uid}','mcp_expenses_writer');"
            )
        fixture.append(
            f"INSERT INTO mcp_expenses.expense(owner_id,amount,receipt) VALUES ('{uid}',{1000 + i},'private {i}');"
        )
    fixture.append("""INSERT INTO rootcx_system.rbac_assignments(user_id,role)
        SELECT id,'travel_review' FROM rootcx_system.users WHERE email LIKE 'employee%@example.test';""")
    sql("BEGIN;\n" + "\n".join(fixture) + "\nCOMMIT;")
    return people


def stress(origin, replica, people, rounds=3):
    def authorize(i):
        c = Client(origin)
        c.connect(people[i], "mcp:read mcp:write")
        return c

    count = len(people)
    start = time.monotonic()
    # Exercise more simultaneous logins than the four Argon2 slots, even
    # on CI runners where hashing 200 passwords at once would exceed the deadline.
    clients = parallel(count, authorize, min(count, 12))
    auth_time = time.monotonic() - start
    gate = threading.Barrier(count, timeout=30)

    def verify(i):
        c = clients[i]
        times = []
        gate.wait()
        for turn in range(rounds):
            c.base = replica if (turn + i) % 2 else origin
            started = time.monotonic()
            output = c.call("list_own", {"operation": "expenses"})
            times.append((time.monotonic() - started) * 1000)
            assert output == {"records": [{"amount": f"{1000 + i}.00"}]}, (i, output)
        directory = c.call("list_operations", {})
        expenses = next(e for e in directory["operations"] if e["operation"] == "expenses")
        assert bool(expenses["createFields"]) == bool(i % 2)
        if i % 2 == 0:
            c.call(
                "create_own",
                dict(operation="expenses", requestId=str(uuid.uuid4()), values={"amount": "50.00"}),
                allowed=False,
            )
        return times

    start = time.monotonic()
    samples = parallel(count, verify, count)
    elapsed = time.monotonic() - start
    times = sorted(t for batch in samples for t in batch)
    print(
        json.dumps(
            dict(
                accounts=count,
                verified_reads=len(times),
                denied_writes=(count + 1) // 2,
                auth_seconds=round(auth_time, 2),
                workload_seconds=round(elapsed, 2),
                read_p50_ms=round(statistics.median(times), 2),
                read_p95_ms=round(times[math.ceil(0.95 * len(times)) - 1], 2),
                read_max_ms=round(times[-1], 2),
            ),
            sort_keys=True,
        )
    )
    return clients
