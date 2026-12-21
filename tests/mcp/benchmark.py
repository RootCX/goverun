"""Run a burst of independent employee requests against two disposable Core replicas."""

import argparse
import json
import math
from pathlib import Path
import statistics
import subprocess
import threading
import time
import uuid
from urllib.parse import urlsplit

from access import configure
from cluster import cluster, fixture
from load import provision, parallel
from people import Person
from provider import inference
from verify import config, login


def burst(clients, people, servers, sql, expected, model, retry):
    n = len(clients)
    gate = threading.Barrier(n, timeout=30)
    peak = [0, 0]
    stop = threading.Event()

    def sample():
        while not stop.is_set():
            for i, core in enumerate(servers):
                rss = subprocess.check_output(["ps", "-o", "rss=", "-p", str(core.process.pid)])
                peak[i] = max(peak[i], int(rss))
            stop.wait(0.15)

    refused = {}

    def invoke(i):
        client = clients[i]
        client.base = servers[i % 2].base
        if i not in refused:
            gate.wait()
        started = time.monotonic()
        msg = client.rpc("tools/call", {"name": "invoke_agent", "arguments": {"agent": "finance"}})
        reply = msg.get("result", {})
        if (
            retry
            and i not in refused
            and reply.get("isError")
            and reply["content"] == [{"type": "text", "text": "Agent capacity reached"}]
        ):
            refused[i] = (uuid.UUID(client.trace), uuid.UUID(people[i].id))
            return None
        assert not reply.get("isError") and "structuredContent" in reply, reply.get("content")
        result = reply["structuredContent"]["result"]
        elapsed = time.monotonic() - started
        assert result == {"outcome": expected}, i
        return elapsed, uuid.UUID(client.trace), uuid.UUID(people[i].id)

    if model is not None:
        model.returned.clear()
    worker = threading.Thread(target=sample)
    worker.start()
    start = time.monotonic()
    try:
        replies = parallel(n, invoke, n)
        initial = time.monotonic() - start
        # Only retry a recorded, pre-execution refusal, never an ambiguous result.
        if refused:
            batch = ",".join(f"('{t}'::uuid,'{u}'::uuid)" for t, u in refused.values())
            assert (
                sql(f"""WITH batch(t,u) AS (VALUES {batch})
                SELECT count(*) FROM batch JOIN rootcx_system.governance_evidence e ON e.trace=t
                WHERE e.subject=u AND e.kind='mcp.agent' AND e.action='capacity' AND NOT e.allowed
                AND NOT EXISTS (SELECT FROM rootcx_system.governance_evidence a
                     WHERE a.trace=t AND a.kind IN ('mcp.agent','mcp.business') AND a.allowed)""")
                == str(len(refused))
            )
            pending = sorted(refused)
            for i, reply in zip(pending, parallel(len(pending), lambda j: invoke(pending[j]), 8)):
                replies[i] = reply
        seconds = time.monotonic() - start
    finally:
        stop.set()
        worker.join()
    assert len({trace for _, trace, _ in replies}) == n
    traced = ",".join(f"('{t}'::uuid,'{u}'::uuid)" for _, t, u in replies)
    # Every human has exactly one read in their own trace, a root result and a
    # child linked to it. Do not equate 200 HTTP successes with 200 valid tasks.
    assert sql(f"""WITH batch(t,u) AS (VALUES {traced}), events AS (
        SELECT e.* FROM rootcx_system.governance_evidence e JOIN batch ON e.trace=t
        WHERE e.subject=u AND e.allowed AND e.kind IN ('mcp.agent','mcp.business')
    ), passed AS (
        SELECT trace FROM events GROUP BY trace
        HAVING count(*) FILTER(WHERE kind='mcp.business' AND action='read')=1
           AND count(*) FILTER(WHERE kind='mcp.agent' AND action='result')=2
           AND max(details->>'execution') FILTER(WHERE action='result' AND app_id='mcp.pilot.finance')
             = max(details->>'parent_execution') FILTER(WHERE action='result' AND app_id='mcp.pilot.travel')
    ) SELECT count(*) FROM passed""") == str(n)
    if model is not None:
        assert sorted(model.returned, key=str) == sorted(
            [{"records": [{"amount": f"{1000 + i}.00"}]} for i in range(n)], key=str
        )
    times = sorted(elapsed * 1000 for elapsed, _, _ in replies)
    print(
        json.dumps(
            dict(
                employees=n,
                first_pass=n - len(refused),
                capacity_retries=len(refused),
                burst_seconds=round(initial, 3),
                verified_traces=n,
                wall_seconds=round(seconds, 3),
                tasks_per_second=round(n / seconds, 2),
                attempt_p50_ms=round(statistics.median(times), 1),
                attempt_p95_ms=round(times[math.ceil(0.95 * n) - 1], 1),
                max_ms=round(times[-1], 1),
                core_peak_rss_mib=[round(v / 1024, 1) for v in peak],
            )
        ),
        flush=True,
    )


def run(args):
    with inference() as model:
        policy = config(model.server_port)
        if args.agents_file:
            agents = json.loads(args.agents_file.read_text())
            for rule in agents:
                endpoint = urlsplit(rule["endpoint"])
                assert endpoint.hostname == "127.0.0.1" and endpoint.scheme == "http"
            policy["agents"] = agents
        expected = policy["agents"][0]["outcomes"][0]
        with cluster(policy) as (a, b, bootstrap, sql):
            admin = Person("admin@example.test")
            admin.enroll(a.base, bootstrap, True)
            demo = [
                admin.invite(a.base, name + "@example.test") for name in ("lea", "paul", "sarah")
            ]
            a.stop()
            fixture(sql, demo)
            a.start()
            b.start()
            configure(a.base, admin, demo[:2])
            n = max(args.levels)
            staff = provision(a.base, admin, n, sql)
            clients = parallel(n, lambda i: login(a.base, staff[i], read_only=True), 3)
            for size in args.levels:
                burst(
                    clients[:size],
                    staff,
                    (a, b),
                    sql,
                    expected,
                    None if args.agents_file else model,
                    args.retry_capacity,
                )


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O. This test requires assertions.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--levels", type=int, nargs="+", default=[10, 25, 50, 100, 200])
    parser.add_argument(
        "--agents-file", type=Path, help="Local, test-only finance and travel endpoints"
    )
    parser.add_argument(
        "--retry-capacity",
        action="store_true",
        help="Report saturation and replay only pre-execution refusals with eight clients",
    )
    args = parser.parse_args()
    if not all(1 <= n <= 200 for n in args.levels):
        parser.error("Choose between 1 and 200 accounts")
    run(args)
