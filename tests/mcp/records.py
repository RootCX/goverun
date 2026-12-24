"""Run python3 -B tests/mcp/records.py after building Core. Disposable database only."""

from concurrent.futures import ThreadPoolExecutor
import json
import uuid

from access import configure
from admin import approve, command
from client import Client
from cluster import cluster, fixture
from people import Person
from provider import inference


def main():
    from verify import config, login

    with inference() as model:
        settings = config(model.server_port)
        source, destination = settings["operations"]
        source.update(fields=["id", "amount"], recordSelection=True, maxRows=5)
        destination.update(sourceOperation="expenses")
        settings["agents"][0].update(sourceOperation="expenses")
        with cluster(settings) as (a, b, bootstrap, sql):
            admin = Person("admin@example.test")
            admin.enroll(a.base, bootstrap, True)
            lea, paul, sarah = [
                admin.invite(a.base, name + "@example.test") for name in ("lea", "paul", "sarah")
            ]
            a.stop()
            fixture(sql, [lea, paul, sarah])
            # Two claims have the same amount. An amount is never a selector.
            sql(f"""INSERT INTO mcp_expenses.expense(owner_id,amount,memo)
                VALUES ('{lea.id}',42,'private memo L2'),('{lea.id}',59,'private memo L3');
                UPDATE rootcx_system.rbac_roles SET permissions=array_append(permissions,
                'app:mcp_expenses:mcp:reimbursement.review') WHERE name='mcp_expenses_reviewer'""")
            a.start()
            b.start()
            configure(a.base, admin, [lea, paul])
            caller, other = login(a.base, lea), login(a.base, paul, True)
            ops = caller.call("list_operations", {})["operations"]
            assert ops[0]["recordSelection"] and ops[1]["sourceOperation"] == "expenses"
            listing = dict(operation="expenses")
            rows = caller.call("list_own", listing)["records"]
            assert len(rows) == 3
            assert all(set(r["values"]) == {"id", "amount"} for r in rows)
            first, second, third = sorted(rows, key=lambda row: row["values"]["amount"])
            ref = first["record"]
            assert first["values"]["amount"] == second["values"]["amount"] == "42.00"
            assert ref != second["record"] and ref["id"] == first["values"]["id"]
            selected = dict(listing, record=ref)
            assert caller.call("list_own", selected) == {"records": [first["values"]]}
            other.call("list_own", selected, allowed=False)
            caller.call("list_own", dict(listing, record=None), allowed=False)
            swapped = dict(ref, id=second["record"]["id"])
            caller.call("list_own", dict(listing, record=swapped), allowed=False)
            task = dict(agent="finance", record=ref)
            caller.call("invoke_agent", {"agent": "finance"}, allowed=False)
            other.call("invoke_agent", task, allowed=False)
            assert caller.call("invoke_agent", task) == {"outcome": "compliant"}
            assert model.returned == [{"records": [first["values"]]}]
            print("Two equal amounts, one selected row, correct delegated projection", caller.trace)

            def create(row):
                return dict(
                    operation="reimbursement",
                    requestId=str(uuid.uuid4()),
                    record=row["record"],
                    values={"amount": row["values"]["amount"]},
                )

            def decide(core, proposal, who=sarah, expect=200, review=False):
                path = "/api/v1/mcp/approvals" + ("/review" if review else "")
                body = proposal if review else dict(proposal, approve=True)
                _, raw = Client(core.base).send(path, body=body, bearer=who.access, expect=expect)
                return json.loads(raw) if expect == 200 else None

            creation = create(first)
            caller.call("create_own", dict(creation, values={"amount": "40.00"}), allowed=False)
            pending = caller.call("create_own", creation)
            proposal = pending["proposal"]
            assert proposal == dict(creation, mandateId=pending["mandateId"])
            alternate = dict(creation, record=second["record"])
            caller.call("create_own", alternate, allowed=False)
            decide(a, proposal, lea, 403)
            decide(b, dict(proposal, record=second["record"]), expect=403)
            sql("""UPDATE rootcx_system.rbac_roles SET permissions=array_remove(permissions,
                'app:mcp_expenses:mcp:reimbursement.review') WHERE name='mcp_expenses_reviewer'""")
            decide(a, proposal, expect=403)
            sql("""UPDATE rootcx_system.rbac_roles SET permissions=array_append(permissions,
                'app:mcp_expenses:mcp:reimbursement.review') WHERE name='mcp_expenses_reviewer'""")
            assert decide(a, proposal, review=True)["source"] == first["values"]
            # Even a hidden column update invalidates an old reference.
            sql(f"UPDATE mcp_expenses.expense SET memo=NULL WHERE id='{uuid.UUID(ref['id'])}'")
            caller.call("list_own", selected, allowed=False)
            caller.call("invoke_agent", task, allowed=False)
            assert model.returned == [{"records": [first["values"]]}]
            decide(b, proposal, expect=403)
            decide(a, proposal, expect=403, review=True)
            assert sql("SELECT count(*) FROM mcp_expenses.reimbursement") == "0"
            print("Self, swapped source, changed values and stale version all denied")

            pending = caller.call("create_own", create(second))
            proposal = pending["proposal"]
            with ThreadPoolExecutor(2) as workers:
                results = list(workers.map(lambda core: decide(core, proposal), (a, b)))
            assert results[0] == results[1] and results[0]["status"] == "created"
            assert results[0]["record"] == second["record"]
            decide(a, proposal, expect=403, review=True)
            duplicate = caller.call("create_own", create(second))["proposal"]
            decide(b, duplicate, expect=403)
            plan = command(a, sarah, "approvals", "review", proposal=duplicate)["plan"]
            rejected = command(
                a, sarah, "approvals", "reject", "--confirm", plan, proposal=duplicate
            )
            assert rejected["status"] == "rejected" and rejected["record"] == second["record"]
            assert (
                sql(f"""SELECT count(*) FROM rootcx_system.mcp_writes w
                JOIN mcp_expenses.reimbursement r ON r.id=w.effect_id
                JOIN mcp_expenses.expense e ON e.id::text=w.source_record
                WHERE w.request_id='{uuid.UUID(proposal["requestId"])}'
                AND e.id='{uuid.UUID(second["record"]["id"])}'
                AND w.source_version='{second["record"]["version"]}'
                AND w.source_entity='expense' AND w.effect_entity='reimbursement'
                AND w.decided_by='{sarah.id}' AND w.requester_id='{lea.id}'
                AND r.owner_id=e.owner_id AND r.amount=e.amount""")
                == "1"
            )
            print("Concurrent replicas created one effect tied to the exact original row")
            approve(a, b, lea, sarah, caller.call("create_own", create(third))["proposal"])
            assert sql("SELECT count(*) FROM mcp_expenses.reimbursement") == "2"
            assert (
                sql("""SELECT count(*) FROM rootcx_system.governance_evidence
                WHERE kind='mcp.business' AND details::text ~ 'private memo|private receipt|42[.]00'""")
                == "0"
            )


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run with Python assertions enabled")
    main()
