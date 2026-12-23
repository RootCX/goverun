"""Exercise bounded resource inspections by a child agent on two Core replicas."""

import uuid
import json

from access import configure
from cluster import cluster, fixture
from people import Person, request
from provider import inference
from verify import config, login


def main():
    with inference() as model:
        settings = config(model.server_port)
        workflow, document, other = (uuid.uuid4() for _ in range(3))
        resources = [
            dict(name="document", appId="mcp_expenses", read=dict(kind="fileSize")),
            dict(
                name="run",
                appId="mcp_expenses",
                read=dict(kind="workflowStatus", workflow=str(workflow)),
            ),
            dict(
                name="action",
                appId="mcp_expenses",
                read=dict(kind="actionAvailable", action="review"),
            ),
        ]
        settings["agents"][1].update(operations=[], resources=resources)
        with cluster(settings) as (a, b, bootstrap, sql):
            admin = Person("admin@example.test")
            admin.enroll(a.base, bootstrap, True)
            lea, paul, sarah = [
                admin.invite(a.base, n + "@example.test") for n in ("lea", "paul", "sarah")
            ]
            workflow = uuid.UUID(
                request(a.base, "/api/v1/workflows", {"name": "Travel"}, lea.access)["id"]
            )
            resources[1]["read"]["workflow"] = str(workflow)
            for core in (a, b):
                core.env["GOVERUN_MCP_AGENTS"] = json.dumps(settings["agents"])
            a.stop()
            fixture(sql, [lea, paul, sarah])
            a.start()
            b.start()
            configure(a.base, admin, [lea, paul])
            sql(f"""INSERT INTO rootcx_system.files(id,app_id,name,size,uploaded_by,content) VALUES
              ('{document}','mcp_expenses','private receipt',4,'{lea.id}','test'),
              ('{other}','mcp_expenses','private receipt',2,'{paul.id}','xx');
              UPDATE rootcx_system.workflows SET enabled=true WHERE id='{workflow}';
              UPDATE rootcx_system.apps SET manifest=jsonb_set(manifest,'{{actions}}',
               '[{{"id":"review","description":"private"}}]') WHERE id='mcp_expenses';
              UPDATE rootcx_system.rbac_roles SET permissions=permissions || ARRAY[
              'app:mcp_expenses:files:read:own','tool:list_actions',
              'app:mcp_expenses:mcp:document.inspect','app:mcp_expenses:mcp:run.inspect',
              'app:mcp_expenses:mcp:action.inspect'] WHERE name='travel_review'""")
            run = request(a.base, f"/api/v1/workflows/{workflow}/run", {}, lea.access)
            execution = uuid.UUID(run["executionId"])
            sql(f"""UPDATE rootcx_system.workflow_executions SET status='succeeded',error='private' WHERE id='{execution}';
              INSERT INTO rootcx_system.workflow_executions(workflow_id,app_id,run_as_user_id,status,error)
              VALUES ('{workflow}','wf-{workflow}','{paul.id}','failed','private');""")
            alice, bob = login(a.base, lea, True), login(a.base, paul, True)
            bob.base = b.base

            info = alice.call("list_operations", {})["tasks"][0]
            assert info["acceptsFileId"] and "workflow status" in info["inspections"]

            def check(c, args, expected=None, file=document):
                model.returned.clear()
                model.resource = args
                task = {"agent": "finance"}
                if file is not None:
                    task["fileId"] = str(file)
                c.call("invoke_agent", task, allowed=expected is not None)
                assert model.returned == ([] if expected is None else [expected])
                if expected is not None:
                    assert (
                        sql(f"""SELECT count(*) FROM rootcx_system.governance_evidence WHERE
                        trace='{uuid.UUID(c.trace)}' AND action='inspect:{args["name"]}' AND allowed
                        AND details::text NOT LIKE '%private%'""")
                        == "1"
                    )

            check(alice, dict(name="document"), {"bytes": "4"})
            check(bob, dict(name="document"))
            check(bob, dict(name="document"), {"bytes": "2"}, other)
            check(alice, dict(name="run"), {"status": "succeeded"}, file=None)
            check(alice, dict(name="document"), file=None)
            check(bob, dict(name="run"), file=other)
            check(alice, dict(name="action"), {"available": True})
            check(alice, dict(name="document", fileId=str(other)))
            check(alice, dict(name="execute"))
            sql("""UPDATE rootcx_system.rbac_roles SET permissions=array_remove(permissions,
                'tool:list_actions') WHERE name='travel_review'""")
            check(alice, dict(name="action"))
            sql("""CREATE TABLE mcp_expenses.storage(id uuid);
            INSERT INTO rootcx_system.rbac_roles(name,permissions)
                SELECT 'legacy_only',array_replace(permissions,'app:mcp_expenses:files:read:own','app:mcp_expenses:storage.read')
                FROM rootcx_system.rbac_roles WHERE name='travel_review';
            UPDATE rootcx_system.rbac_assignments SET role='legacy_only'
                WHERE role='travel_review' AND user_id=(SELECT id FROM rootcx_system.users WHERE email='agent+mcp.pilot.travel@localhost')""")
            check(alice, dict(name="document"))
            print(
                "Verified file owner, own workflow, action availability, minimal projections and denied targets."
            )


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Run without -O. This test requires assertions.")
    main()
