"""Run python3 -B tests/mcp/verify.py [--accounts 200] after building Core and the Goverun CLI."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
import subprocess
import threading
import uuid

from access import configure
from client import Client
from cluster import CLI, cluster, fixture
from load import provision, stress
from people import Person, request
from provider import inference


def config(port):
    client = dict(
        name="Qualification",
        client_id="qualification",
        policy="pilot",
        redirect_uris=["http://127.0.0.1:19876/callback"],
        scopes=["mcp:read", "mcp:write"],
    )
    route = dict(
        policy="pilot", endpoint=f"http://127.0.0.1:{port}/v1/responses", outcomes=["compliant"]
    )
    return dict(
        clients=[client, dict(client, name="Viewer", client_id="viewer", scopes=["mcp:read"])],
        operations=[
            dict(
                policy="pilot",
                operation="expenses",
                appId="mcp_expenses",
                entity="expense",
                fields=["amount"],
                createFields=["amount"],
            ),
            dict(
                policy="pilot",
                operation="reimbursement",
                appId="mcp_expenses",
                entity="reimbursement",
                fields=[],
                createFields=["amount"],
                approvalRequired=True,
            ),
        ],
        agents=[
            dict(
                route,
                agent="finance",
                entry=True,
                model="finance",
                children=["travel"],
                instructions="Ask travel for a policy check.",
            ),
            dict(
                route,
                agent="travel",
                model="travel",
                operations=["expenses"],
                instructions="Review your expenses.",
            ),
        ],
    )


def login(origin, person, read_only=False):
    c = Client(origin, "viewer" if read_only else "qualification")
    c.connect(person, "mcp:read" if read_only else "mcp:read mcp:write")
    return c


def revoke(c):
    c.send("/oauth/revoke", form=dict(client_id=c.client, token=c.tokens["access_token"]))
    c.rpc("tools/list", status=401)


def own(c):
    return c.call("list_own", {"operation": "expenses"})


def write(operation="expenses"):
    return dict(operation=operation, requestId=str(uuid.uuid4()), values={"amount": "37.09"})


def review(base, pending, creation, who, expect=200, approve=True):
    decision = dict(creation, mandateId=pending["mandateId"], approve=approve)
    return Client(base).send(
        "/api/v1/mcp/approvals", body=decision, bearer=who.access, expect=expect
    )[1]


def count(sql, entity):
    return int(sql(f"SELECT count(*) FROM mcp_expenses.{entity}"))


def cli(core, person, *args, denied=False):
    result = subprocess.run(
        [CLI, *args, "--json"],
        capture_output=True,
        text=True,
        env=dict(
            HOME=str(core.path),
            PATH=os.environ["PATH"],
            GOVERUN_SERVER=core.base.replace("localhost", "127.0.0.1"),
            GOVERUN_TOKEN=person.access,
        ),
    )
    if denied:
        assert result.returncode and "403" in result.stderr, result.stderr
        return
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


def grants(a, b, sql, admin, lea, paul, sarah):
    unlinked = Client(a.base)
    unlinked.rpc("tools/list", bearer=admin.access, status=401)
    service = request(a.base, "/api/v1/service-accounts", {"slug": "test-bot"}, admin.access)
    key = request(
        a.base,
        f"/api/v1/service-accounts/{service['id']}/credentials",
        {"name": "lab"},
        admin.access,
    )
    credentials = dict(
        grant_type="client_credentials", client_id=service["id"], client_secret=key["key"]
    )
    jwt = json.loads(unlinked.send("/api/v1/auth/token", form=credentials)[1])["access_token"]
    unlinked.send("/api/v1/permissions", bearer=jwt)
    unlinked.rpc("tools/list", bearer=jwt, status=401)
    unlinked.send("/oauth/token", form=credentials, expect=401)
    print("Service token valid for its own account, rejected for personal tools")
    unlinked.send("/mcp", body={}, expect=401)
    outsider = admin.invite(a.base, "outside@example.test")
    assert unlinked.authorize(outsider, denied=True) is None
    lc = login(a.base, lea)
    pc = login(a.base, paul, True)
    pc.base = b.base
    with ThreadPoolExecutor(2) as ex:
        rows = list(ex.map(own, [lc, pc]))
    assert rows == [{"records": [{"amount": v}]} for v in ("42.00", "15.50")]
    print("Personal reads", rows, lc.trace, pc.trace)
    for key in ["user", "agent", "owner_id", "session", "onBehalfOf", "fields"]:
        pc.call("list_own", {"operation": "expenses", key: lea.id}, allowed=False)
    for tool in ["get_project_context", "get_app", "create_records", "validate_manifest"]:
        lc.call(tool, {}, allowed=False)
    pc.call("invoke_agent", {"agent": "travel"}, allowed=False)
    pc.call("create_own", write(), allowed=False)
    assert count(sql, "expense") == 2
    request(
        a.base,
        "/api/v1/roles/assign",
        dict(role="mcp_expenses_writer", email=paul.email),
        admin.access,
    )
    pc.call("create_own", write(), allowed=False)
    assert count(sql, "expense") == 2
    limited = Client(a.base)
    limited.connect(paul, "mcp:read")
    limited.call("create_own", write("unknown"), allowed=False)
    limited.expect_write_challenge("create_own", write())
    assert count(sql, "expense") == 2
    assert own(limited) == rows[1]
    revoke(limited)
    pc = login(a.base, paul)
    command = write()
    made = pc.call("create_own", command)
    assert made["status"] == "created"
    print("Write with role + fresh scope", pc.trace)
    a.stop()
    pc.base = b.base
    assert pc.call("create_own", command) == made
    assert count(sql, "expense") == 3
    pc.call("create_own", dict(command, values={"amount": "10.90"}), allowed=False)
    a.start()
    assert count(sql, "expense") == 3
    assert own(lc) == rows[0]
    personal = cli(a, paul, "connections")
    assert len(personal) == 2 and len(cli(b, lea, "connections")) == 1
    assert made["mandateId"] in [g["id"] for g in personal]
    request(a.base, "/api/v1/mcp/grants/" + made["mandateId"], token=lea.access, method="DELETE")
    pc.rpc("tools/list")
    cli(b, paul, "connections", "revoke", made["mandateId"])
    pc.rpc("tools/list", status=401)
    assert len(cli(a, paul, "connections")) == 1
    print("Stopped issuer, replayed once on replica, restarted, exactly one effect")
    creation = write("reimbursement")
    pending = lc.call("create_own", creation)
    assert pending["status"] == "pending"
    Client(b.base).send(
        "/api/v1/mcp/approvals",
        body=dict(creation, mandateId=pending["mandateId"], approve=True),
        bearer=lc.tokens["access_token"],
        expect=401,
    )
    review(b.base, pending, creation, lea, 403)
    review(a.base, pending, dict(creation, values={"amount": "71.00"}), sarah, 403)
    assert count(sql, "reimbursement") == 0
    with ThreadPoolExecutor(2) as ex:
        results = list(
            ex.map(lambda server: review(server, pending, creation, sarah), [a.base, b.base])
        )
    assert all(json.loads(r)["status"] == "created" for r in results)
    assert count(sql, "reimbursement") == 1
    assert (
        sql(f"""SELECT count(*) FROM rootcx_system.mcp_writes w
        JOIN mcp_expenses.reimbursement r ON r.id::text = w.effect_id::text
        WHERE w.decided_by='{sarah.id}' AND w.requester_id='{lea.id}'
        AND w.request_id='{creation["requestId"]}' AND r.owner_id=w.requester_id AND r.amount=37.09""")
        == "1"
    )
    print(
        "Independent reviewer, changed parameters denied, concurrent approvals",
        creation["requestId"],
    )
    other = write("reimbursement")
    before = lc.call("create_own", other)
    revoke(lc)
    lc = login(a.base, lea)
    review(b.base, before, other, sarah, 403)
    lc.call("create_own", other, allowed=False)
    assert count(sql, "reimbursement") == 1
    print("Reconnection did not revive the approval")
    return lc


def delegation(a, b, sql, admin, lea, c, provider):
    def invoke(allowed):
        return c.call("invoke_agent", {"agent": "finance"}, allowed=allowed)

    assert invoke(True) == {"outcome": "compliant"}
    assert provider.returned == [{"records": [{"amount": "42.00"}]}]
    print("Finance -> Travel", c.trace)
    evidence = request(a.base, "/api/v1/audit/evidence?trace=" + c.trace, token=admin.access)
    assert cli(b, admin, "connections", "trace", c.trace) == evidence
    cli(a, lea, "connections", "trace", c.trace, denied=True)
    chain = [e for e in evidence if e["kind"] == "mcp.agent" and e["action"] == "invoke"]
    assert (
        len(chain) == 2
        and chain[0]["details"]["execution"] == chain[1]["details"]["parent_execution"]
    )
    assert chain[1]["authority"]["chain"] == ["mcp.pilot.finance", "mcp.pilot.travel"]
    assert all("create" not in p for e in chain for p in e["authority"]["effective"])
    assert (
        sql(f"""SELECT count(*) FROM rootcx_system.governance_evidence
        WHERE trace='{uuid.UUID(c.trace)}' AND kind='mcp.agent' AND allowed AND subject='{lea.id}'
        AND action='invoke'""")
        == "2"
    )
    for mode in ["duplicate", "free_text", "escalate", "spoof"]:
        provider.mode = mode
        invoke(False)
    for remove in ["role", "grant"]:
        # Reconnect within the paused turn. A new authenticator window can
        # take longer than the provider's timeout on a fast test machine.
        if remove == "grant":
            lea.wait_for_code()
        provider.mode = "pause"
        provider.entered.clear()
        provider.resume.clear()
        previous = len(provider.returned)
        with ThreadPoolExecutor(1) as ex:
            pending = ex.submit(invoke, False)
            assert provider.entered.wait(10)
            try:
                if remove == "grant":
                    old = Client(b.base)
                    old.tokens = c.tokens
                    revoke(old)
                    fresh = login(a.base, lea)
                else:
                    request(
                        b.base,
                        "/api/v1/roles/revoke",
                        dict(role="travel_review", email="agent+mcp.pilot.travel@localhost"),
                        admin.access,
                    )
            finally:
                provider.resume.set()
            pending.result()
        assert len(provider.returned) == previous
        if remove == "role":
            request(
                b.base,
                "/api/v1/roles/assign",
                dict(role="travel_review", email="agent+mcp.pilot.travel@localhost"),
                admin.access,
            )
        else:
            c.rpc("tools/list", status=401)
            c = fresh
    provider.mode = "normal"
    assert invoke(True) == {"outcome": "compliant"}
    assert count(sql, "expense") == 3 and count(sql, "reimbursement") == 1
    print(
        "Restricted proposals, revoked child role and revoked parent during wait, reconnected",
        c.trace,
    )
    return c


def main(n):
    with inference() as model, cluster(config(model.server_port)) as (a, b, bootstrap, sql):
        admin = Person("admin@example.test")
        admin.enroll(a.base, bootstrap, True)
        people = [admin.invite(a.base, name + "@example.test") for name in ("lea", "paul", "sarah")]
        a.stop()
        fixture(sql, people)
        a.start()
        b.start()
        configure(a.base, admin, people[:2])
        c = grants(a, b, sql, admin, *people)
        c = delegation(a, b, sql, admin, people[0], c, model)
        assert (
            sql("""SELECT count(*) FROM rootcx_system.governance_evidence
                    WHERE kind LIKE 'mcp.%' AND details::text ~ 'private receipt|private memo|Bearer |access_token|refresh_token|unapproved reply'""")
            == "0"
        )
        if n:
            staff = provision(a.base, admin, n, sql)
            peak = [0, 0]
            stop = threading.Event()

            def sample():
                while not stop.wait(0.15):
                    for i, core in enumerate([a, b]):
                        rss = subprocess.check_output(
                            ["ps", "-o", "rss=", "-p", str(core.process.pid)]
                        )
                        peak[i] = max(peak[i], int(rss))

            worker = threading.Thread(target=sample, daemon=True)
            worker.start()
            try:
                clients = stress(a.base, b.base, staff)
                model.returned.clear()
                with ThreadPoolExecutor(8) as workers:
                    outcomes = list(
                        workers.map(
                            lambda cl: cl.call("invoke_agent", {"agent": "finance"}), clients
                        )
                    )
                assert outcomes == [{"outcome": "compliant"}] * n
                assert all(len(entry["records"]) == 1 for entry in model.returned)
                assert sorted(entry["records"][0]["amount"] for entry in model.returned) == sorted(
                    f"{1000 + i}.00" for i in range(n)
                )
                traced = ",".join(
                    f"('{uuid.UUID(cl.trace)}'::uuid,'{uuid.UUID(p.id)}'::uuid)"
                    for cl, p in zip(clients, staff)
                )
                assert (
                    sql(f"""WITH batch(t,u) AS (VALUES {traced})
                    SELECT count(*) FROM batch JOIN rootcx_system.governance_evidence e
                    ON e.trace=t AND e.subject=u WHERE e.kind='mcp.business' AND e.action='read' AND e.allowed""")
                    == str(n)
                )
                print("Verified delegated tasks and traced subjects", n)
            finally:
                stop.set()
                worker.join()
            assert count(sql, "expense") == 3 + n
            print("Peak sampled RSS per Core in MiB", [round(k / 1024, 1) for k in peak])
        b.stop()
        old = b.env["GOVERUN_MCP_OPERATIONS"]
        b.env["GOVERUN_MCP_OPERATIONS"] = "[]"
        b.env["GOVERUN_MCP_AGENTS"] = "[]"
        b.start()
        c.rpc("tools/list", status=401)
        b.stop()
        b.env["GOVERUN_MCP_OPERATIONS"] = old
        b.env["GOVERUN_MCP_AGENTS"] = a.env["GOVERUN_MCP_AGENTS"]
        b.start()
        c.rpc("tools/list", status=401)
        print("Policy rollback did not restore old grants")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run with Python assertions enabled")
    args = argparse.ArgumentParser()
    args.add_argument("--accounts", type=int, default=0)
    main(args.parse_args().accounts)
