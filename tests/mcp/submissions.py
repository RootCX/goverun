"""One selected record, a delegated proposal, then a different human on either Core."""

from concurrent.futures import ThreadPoolExecutor
import json
import uuid

from access import configure
from admin import approve, command
from client import Client
from cluster import cluster, fixture
from people import Person
from provider import inference
from verify import config, login, revoke


def settings(port):
    policy = config(port)
    source, dest = policy["operations"]
    source.update(fields=["id", "amount"], recordSelection=True)
    dest.update(
        sourceOperation="expenses",
        submitVia=dict(agent="finance", outcome="submit", check=dict(agent="travel", outcome="compliant")),
    )
    finance, travel = policy["agents"]
    finance.update(sourceOperation="expenses", outcomes=["submit", "declined"])
    travel.update(outcomes=["compliant", "ineligible"])
    return policy


def main():
    with inference() as model, cluster(settings(model.server_port)) as (a, b, bootstrap, sql):
        admin = Person("admin@example.test")
        admin.enroll(a.base, bootstrap, True)
        lea, paul, sarah = [
            admin.invite(a.base, name + "@example.test") for name in ("lea", "paul", "sarah")
        ]
        a.stop()
        fixture(sql, [lea, paul, sarah])
        sql(f"""INSERT INTO mcp_expenses.expense(owner_id,amount,memo)
                VALUES ('{lea.id}',42,'private second'),('{lea.id}',59,'private third');
                INSERT INTO rootcx_system.rbac_assignments(user_id,role)
                VALUES ('{paul.id}','mcp_expenses_writer');
                UPDATE rootcx_system.rbac_roles SET permissions=array_append(permissions,
                'app:mcp_expenses:mcp:reimbursement.review') WHERE name='mcp_expenses_reviewer'""")
        a.start()
        b.start()
        configure(a.base, admin, [lea, paul])
        lea_client, paul_client = login(a.base, lea), login(a.base, paul)
        viewer = login(a.base, paul, True)
        paul_client.base = b.base
        model.finance_outcome = "submit"
        catalog = lea_client.call("list_operations", {})
        assert catalog["tasks"][0]["submission"] == "reimbursement"
        assert catalog["operations"][1]["submitVia"] == "finance"
        assert viewer.call("list_operations", {})["agents"] == []

        def records(client):
            return client.call("list_own", dict(operation="expenses"))["records"]

        def task(row):
            return dict(agent="finance", record=row["record"], requestId=str(uuid.uuid4()))

        def decide(core, proposal, who=sarah, expect=200):
            _, raw = Client(core.base).send(
                "/api/v1/mcp/approvals", body=dict(proposal, approve=True), bearer=who.access, expect=expect
            )
            if expect == 200:
                return json.loads(raw)

        first, second, third = sorted(records(lea_client), key=lambda row: row["values"]["amount"])
        assert first["values"]["amount"] == second["values"]["amount"] == "42.00"
        one, two = task(first), task(records(paul_client)[0])
        viewer.call("invoke_agent", task(records(viewer)[0]), allowed=False)
        limited = Client(a.base)
        limited.connect(paul, "mcp:read")
        limited.expect_write_challenge("invoke_agent", task(records(limited)[0]))
        assert limited.call("list_operations", {})["agents"] == []
        revoke(limited)
        lea_client.call("invoke_agent", dict(agent="finance", record=one["record"]), allowed=False)
        paul_client.call("invoke_agent", one, allowed=False)
        lea_client.call("invoke_agent", dict(one, values={"amount": "43.00"}), allowed=False)
        lea_client.call("create_own", dict(
            requestId=one["requestId"], operation="reimbursement", record=one["record"],
            values={"amount": "42.00"},
        ), allowed=False)
        model.outcomes = {"42.00": "ineligible"}
        lea_client.call("invoke_agent", one, allowed=False)
        model.finance_outcome = "declined"
        assert lea_client.call("invoke_agent", one) == {"outcome": "declined"}
        assert sql("SELECT count(*) FROM rootcx_system.mcp_writes") == "0"
        print("Read-only connection, direct submission, missing request ID and failed check enforced")

        model.outcomes = {}
        model.finance_outcome = "submit"
        with ThreadPoolExecutor(2) as workers:
            calls = [workers.submit(c.call, "invoke_agent", t) for c, t in [(lea_client, one), (paul_client, two)]]
            pending, other = [f.result() for f in calls]
        assert pending["status"] == other["status"] == "pending"
        proposal, pauls = pending["proposal"], other["proposal"]
        assert proposal["values"] == {"amount": "42.00"} and proposal["record"] == one["record"]
        assert pauls["values"] == {"amount": "15.50"} and pauls["record"] == two["record"]
        assert sql("SELECT count(*) FROM mcp_expenses.reimbursement") == "0"
        trace = lea_client.trace
        assert lea_client.call("invoke_agent", one) == pending
        lea_client.call("invoke_agent", dict(one, record=second["record"]), allowed=False)
        decide(b, proposal, lea, 403)
        decide(b, dict(proposal, values={"amount": "43.00"}), expect=403)
        decide(b, dict(proposal, record=second["record"]), expect=403)
        decide(b, dict(proposal, mandateId=pauls["mandateId"]), expect=403)
        # Review on another replica after the originating process has gone away.
        a.stop()
        reviewed = command(b, sarah, "approvals", "review", proposal=proposal)["review"]
        assert reviewed["requesterId"] == lea.id
        assert reviewed["delegation"]["trace"] == trace
        finance, travel = reviewed["delegation"]["steps"]
        assert finance["agent"] == "finance" and finance["outcome"] == "submit"
        assert travel["parent"] == finance["execution"] and travel["agent"] == "travel"
        assert travel["outcome"] == "compliant" and travel["read"]
        a.start()
        print("Léa and Paul isolated, original trace retained through retry and Core restart", trace)

        for agent, role in [("travel", "travel_review"), ("finance", "mcp_expenses_writer")]:
            user = f"(SELECT id FROM rootcx_system.users WHERE email='agent+mcp.pilot.{agent}@localhost')"
            sql(f"DELETE FROM rootcx_system.rbac_assignments WHERE user_id={user} AND role='{role}'")
            decide(b, proposal, expect=403)
            command(a, sarah, "approvals", "review", proposal=proposal, error="403")
            sql(f"INSERT INTO rootcx_system.rbac_assignments(user_id,role) VALUES ({user},'{role}')")
        revoke(paul_client)
        decide(b, pauls, expect=403)
        assert sql("SELECT count(*) FROM mcp_expenses.reimbursement") == "0"
        print("Revoked child and parent rights, revoked mandate and changed proposal refused")

        with ThreadPoolExecutor(2) as workers:
            results = list(workers.map(lambda core: decide(core, proposal), (a, b)))
        assert results[0] == results[1] and results[0]["status"] == "created"
        assert lea_client.call("invoke_agent", one)["status"] == "created"
        assert sql(f"""SELECT count(*) FROM rootcx_system.mcp_writes w
            JOIN mcp_expenses.reimbursement r ON r.id=w.effect_id
            WHERE w.delegation->>'trace'='{uuid.UUID(trace)}' AND w.decided_by='{sarah.id}'
            AND r.owner_id=w.requester_id AND r.owner_id='{lea.id}' AND r.amount=42""") == "1"
        assert sql(f"""SELECT count(*) FROM rootcx_system.governance_evidence
            WHERE kind='mcp.business' AND action='approve' AND details->>'outcome'='created'
            AND details->'delegation'->>'trace'='{uuid.UUID(trace)}'""") == "1"
        print("Concurrent independent decisions committed one effect and one linked creation event")
        stale = lea_client.call("invoke_agent", task(second))["proposal"]
        sql(f"UPDATE mcp_expenses.expense SET memo=NULL WHERE id='{uuid.UUID(second['record']['id'])}'")
        decide(b, stale, expect=403)
        reject = lea_client.call("invoke_agent", task(third))["proposal"]
        plan = command(a, sarah, "approvals", "review", proposal=reject)["plan"]
        rejected = command(a, sarah, "approvals", "reject", "--confirm", plan, proposal=reject)
        assert rejected["status"] == "rejected"
        decide(b, reject, expect=403)
        assert sql("SELECT count(*) FROM mcp_expenses.reimbursement") == "1"
        approve(a, b, lea, sarah, lea_client.call("invoke_agent", task(third))["proposal"])
        assert sql("SELECT count(*) FROM mcp_expenses.reimbursement") == "2"
        print("Source changes and rejected requests blocked, independent CLI approval passed")


if __name__ == "__main__":
    main()
