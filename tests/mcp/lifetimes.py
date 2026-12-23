"""Exercise MCP expiry and native sign-out with two Core replicas and a disposable DB."""

import json
from uuid import UUID

from cluster import cluster, fixture
from people import Person, request
from verify import config, login, own


def refresh(client, denied=False):
    fields = dict(
        grant_type="refresh_token",
        refresh_token=client.tokens["refresh_token"],
        client_id=client.client,
        resource=client.resource,
    )
    if denied:
        _, body = client.send("/oauth/token", form=fields, expect=400)
        assert json.loads(body)["error"] == "invalid_grant"
    else:
        assert 0 < client.exchange(fields)["expires_in"] <= 300


def main():
    policy = config(8080)
    policy["agents"] = []
    policy["clients"][0].update(grant_ttl_hours=48, idle_timeout_hours=2)
    with cluster(policy) as (a, b, bootstrap, sql):
        admin = Person("admin@example.test")
        admin.enroll(a.base, bootstrap, True)
        people = [
            admin.invite(a.base, f"{name}@example.test")
            for name in ("lea", "paul", "sarah")
        ]
        a.stop()
        fixture(sql, people)
        a.start()
        lea, paul, sarah = people
        request(
            a.base,
            "/api/v1/roles/assign",
            dict(role="mcp_expenses_reader", email=sarah.email),
            admin.access,
        )
        client = login(a.base, lea)
        viewer = login(a.base, paul, True)
        employee = login(a.base, sarah, True)

        def grant(person):
            return UUID(
                sql(
                    f"SELECT id FROM rootcx_system.mcp_grants WHERE user_id='{UUID(person.id)}'"
                )
            )

        primary, secondary = grant(lea), grant(paul)
        for key, hours, idle in [(primary, 48, 2), (secondary, 720, 24)]:
            assert (
                sql(f"""SELECT abs(extract(epoch FROM absolute_expires_at-created_at)-{hours * 3600})<5
                AND abs(extract(epoch FROM expires_at-created_at)-{idle * 3600})<30
                FROM rootcx_system.mcp_grants WHERE id='{key}'""")
                == "t"
            )

        # Advance only the disposable database's deadlines. Never alter the host clock.
        sql(f"""UPDATE rootcx_system.sessions SET expires_at=now()-interval '1 minute'
                WHERE id IN (SELECT session_id FROM rootcx_system.mcp_grants);
            UPDATE rootcx_system.mcp_grants SET expires_at=now()+interval '1 minute'
                WHERE id='{primary}'""")
        b.start()
        client.base = viewer.base = employee.base = b.base
        assert own(employee) == {"records": []}
        for action in ["disable", "enable"]:
            request(
                a.base,
                f"/api/v1/accounts/{action}",
                {"email": sarah.email},
                admin.access,
            )
            employee.rpc("tools/list", status=401)
        refresh(employee, denied=True)
        print(
            "PASS re-enabling a disabled account did not restore its previous connection"
        )
        refresh(client)
        assert own(client) == {"records": [{"amount": "42.00"}]}
        assert (
            sql(f"""SELECT expires_at>now()+interval '119 minutes'
            FROM rootcx_system.mcp_grants WHERE id='{primary}'""")
            == "t"
        )

        sql(f"""UPDATE rootcx_system.mcp_grants SET
            expires_at=now()+interval '45 seconds', absolute_expires_at=now()+interval '1 minute'
            WHERE id='{primary}'""")
        refresh(client)
        assert 0 < client.tokens["expires_in"] <= 60
        assert (
            sql(f"""SELECT expires_at=absolute_expires_at
            FROM rootcx_system.mcp_grants WHERE id='{primary}'""")
            == "t"
        )

        # No successful renewal may move a pre-upgrade grant past its original end.
        legacy = login(a.base, lea, True)
        legacy_id = UUID(
            sql(
                f"SELECT id FROM rootcx_system.mcp_grants WHERE user_id='{lea.id}' AND id<>'{primary}'"
            )
        )
        sql(f"""UPDATE rootcx_system.mcp_grants SET absolute_expires_at=NULL,
              expires_at=now()+interval '2 minutes' WHERE id='{legacy_id}'""")
        refresh(legacy)
        assert legacy.tokens["expires_in"] <= 120

        sql(
            f"UPDATE rootcx_system.mcp_grants SET expires_at=now() WHERE id='{secondary}'"
        )
        viewer.rpc("tools/list", status=401)
        refresh(viewer, denied=True)
        request(a.base, "/api/v1/auth/native/logout", {}, lea.access)
        legacy.rpc("tools/list", status=401)
        client.rpc("tools/list", status=401)
        refresh(client, denied=True)
        assert (
            sql(f"SELECT count(*) FROM rootcx_system.mcp_grants WHERE id='{primary}'")
            == "0"
        )
        print(
            "PASS per-client grant deadlines, session expiry, restart, rotation, idle cutoff and logout"
        )


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run with Python assertions enabled")
    main()
