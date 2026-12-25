"""Run python3 -B tests/mcp/admin.py after building Core and the Goverun CLI. Uses a disposable tenant."""

from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from client import Client
from cluster import CLI, cluster, fixture
from people import Person, request
from provider import inference


def command(core, person, *args, proposal=None, error=None):
    # Use isolated CLI profiles to exercise the ordinary saved-session path.
    server = core.base.replace("localhost", "127.0.0.1")
    with TemporaryDirectory(dir=core.path) as home:
        sessions = Path(home) / ".goverun" / "sessions"
        sessions.mkdir(mode=0o700, parents=True)
        path = sessions / hashlib.sha256(server.encode()).hexdigest()
        path.touch(mode=0o600)
        path.write_text(person.access)
        result = subprocess.run(
            [CLI, *args, "--json"],
            env=dict(HOME=home, PATH=os.environ["PATH"], GOVERUN_SERVER=server),
            input=json.dumps(proposal) if proposal is not None else "",
            text=True,
            capture_output=True,
            timeout=30,
        )
    assert person.access not in result.stdout + result.stderr
    if error is not None:
        assert result.returncode and error in result.stderr and not result.stdout, result.stderr
        return
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


def approve(a, b, lea, sarah, proposal):
    """Exercise an independent review under Sarah's account with a real pending proposal."""
    command(a, lea, "approvals", "review", proposal=proposal, error="403")
    command(a, sarah, "approvals", "approve", proposal=proposal, error="--help")
    report = command(a, sarah, "approvals", "review", proposal=proposal)
    review = report["review"]
    assert report["reviewer"] == dict(id=sarah.id, email=sarah.email)
    assert review["requesterId"] == lea.id and review["status"] == "pending"
    assert all(review[key] == value for key, value in proposal.items()) and review["source"]
    args = ("approvals", "approve", "--confirm", report["plan"])
    command(b, sarah, *args, proposal=proposal, error="differs")
    command(a, sarah, *args, proposal=dict(proposal, values={}), error="403")
    receipt = command(a, sarah, *args, proposal=proposal)
    assert receipt["status"] == "created" and receipt["record"] == proposal["record"]
    assert receipt["reviewer"] == report["reviewer"] and receipt["trace"]
    print("CLI review, changed origin and values refused, independent decision", receipt["trace"])


def discovery(core, expected, pinned):
    client = Client(core.base)
    auth = json.loads(client.send("/.well-known/oauth-authorization-server")[1])
    assert auth["client_id_metadata_document_supported"] is pinned
    assert auth["scopes_supported"] == expected
    for suffix in ("", "/mcp"):
        page = json.loads(client.send("/.well-known/oauth-protected-resource" + suffix)[1])
        assert page["scopes_supported"] == ["mcp:read"]
    challenge = client.send("/mcp", body={}, expect=401)[0]["WWW-Authenticate"]
    assert 'scope="mcp:read"' in challenge


def service_denied(core, admin):
    service = request(core.base, "/api/v1/service-accounts", {"slug": "read-bot"}, admin.access)
    key = request(
        core.base,
        f"/api/v1/service-accounts/{service['id']}/credentials",
        {"name": "lab"},
        admin.access,
    )
    request(
        core.base,
        "/api/v1/roles/assign",
        dict(role="inventory", userId=service["id"]),
        admin.access,
    )
    client = Client(core.base)
    fields = dict(
        grant_type="client_credentials", client_id=service["id"], client_secret=key["key"]
    )
    jwt = json.loads(client.send("/api/v1/auth/token", form=fields)[1])["access_token"]
    assert "admin:mcp.read" in request(core.base, "/api/v1/permissions", token=jwt)["permissions"]
    client.send("/api/v1/mcp/admin/grants", bearer=jwt, expect=403)


def pages(a, admin, sql):
    # More grants than a single inventory page or a single audit response.
    sql("""INSERT INTO rootcx_system.mcp_grants
        (id,session_id,user_id,client_id,policy,revision,resource,scope,redirect_uri,challenge,expires_at)
        SELECT gen_random_uuid(),session_id,user_id,client_id,policy,revision,resource,scope,
               redirect_uri,challenge,expires_at
        FROM (SELECT * FROM rootcx_system.mcp_grants LIMIT 1) g CROSS JOIN generate_series(1,501)""")
    grants = []
    after = ()
    for size in (200, 200, 101):
        page = command(a, admin, "connections", "--admin", "--policy", "pilot", *after)
        assert len(page["grants"]) == size
        grants.extend(g["id"] for g in page["grants"])
        after = ("--after", page["next"])
    assert page["next"] is None and len(set(grants)) == 501
    args = ("connections", "revoke", "--admin", "--policy", "pilot")
    plan = command(a, admin, *args)
    assert plan["count"] == 501
    receipt = command(a, admin, *args, "--confirm", plan["plan"])
    audit = command(a, admin, "connections", "trace", receipt["trace"])
    revoked = [e["details"]["grant_id"] for e in audit if e["action"] == "admin_disconnect"]
    assert sorted(revoked) == sorted(grants)
    print("Every revocation accounted for across inventory and audit pages", len(revoked))


def main():
    from verify import config, configure, login

    with inference() as model:
        settings = config(model.server_port)
        document = "https://registered.invalid/metadata.json"
        settings["clients"].append(
            dict(settings["clients"][1], client_id=document, metadata_document=True)
        )
        with cluster(settings) as (a, b, bootstrap, sql):
            discovery(a, ["mcp:read", "mcp:write"], True)
            admin = Person("admin@example.test")
            admin.enroll(a.base, bootstrap, True)
            lea, paul, sarah = [
                admin.invite(a.base, name + "@example.test") for name in ("lea", "paul", "sarah")
            ]
            a.stop()
            fixture(sql, [lea, paul, sarah])
            a.start()
            b.start()
            configure(a.base, admin, [lea, paul])
            pinned = Client(a.base, document)
            pinned.connect(admin)
            pinned.rpc("tools/list")
            personal = command(a, admin, "connections")
            assert personal[0]["client_id"] == document
            command(a, admin, "connections", "revoke", personal[0]["id"])
            pinned.rpc("tools/list", status=401)
            lc = login(a.base, lea)
            pc = login(a.base, paul, True)
            endpoint = "/api/v1/mcp/admin/grants"
            revoke = ("connections", "revoke", "--admin")
            inventory = ("connections", "--admin")
            assert not command(a, admin, "connections")
            command(a, lea, *inventory, error="403")
            command(a, lea, *revoke, "--all", error="403")
            lc.send(endpoint, bearer=lc.tokens["access_token"], expect=401)
            for body in ({}, {"target": {}}, {"target": {"kind": "all", "id": lea.id}}):
                lc.send(endpoint + "/revoke", body=body, bearer=admin.access, expect=400)
            for args in ((), ("--all", "--user", lea.id), ("--user", lea.id, "--user", paul.id)):
                command(a, admin, *revoke, *args, error="--help")
            page = command(a, admin, *inventory)
            assert {g["email"] for g in page["grants"]} == {lea.email, paul.email}
            assert page["next"] is None
            for row in page["grants"]:
                assert set(row) == {
                    "id",
                    "user_id",
                    "email",
                    "client_id",
                    "policy",
                    "scope",
                    "created_at",
                    "expires_at",
                }
            grant = command(a, admin, *inventory, "--user", lea.id)["grants"][0]["id"]
            command(a, admin, "connections", "revoke", grant, error="your account")

            def permit(name, person, permission):
                request(
                    a.base, "/api/v1/roles", dict(name=name, permissions=[permission]), admin.access
                )
                request(
                    a.base,
                    "/api/v1/roles/assign",
                    dict(role=name, email=person.email),
                    admin.access,
                )

            permit("inventory", sarah, "admin:mcp.read")
            service_denied(a, admin)
            permit("disconnect", paul, "admin:mcp.revoke")
            assert len(command(a, sarah, *inventory)["grants"]) == 2
            command(a, sarah, *revoke, grant, error="403")
            command(a, paul, *inventory, error="403")
            command(a, paul, *revoke, "--user", lea.id, error="403")
            plan = command(a, paul, *revoke, grant)
            assert not plan["revoked"] and plan["count"] == 1
            confirm = ("--confirm", plan["plan"])
            command(a, admin, *revoke, grant, *confirm, error="409")
            assert len(command(a, admin, *inventory)["grants"]) == 2
            print("Isolated personal grants, independent tenant read and revocation roles")

            # Revoke on the second replica while a delegated read waits for inference.
            model.mode = "pause"
            with ThreadPoolExecutor(1) as pool:
                task = pool.submit(lc.call, "invoke_agent", {"agent": "finance"}, False)
                assert model.entered.wait(10)
                try:
                    result = command(b, paul, *revoke, grant, *confirm)
                    assert result["count"] == 1 and result["revoked"]
                finally:
                    model.resume.set()
                task.result()
            assert not model.returned
            lc.rpc("tools/list", status=401)
            lc.send(
                "/oauth/token",
                form=dict(
                    client_id=lc.client,
                    grant_type="refresh_token",
                    resource=lc.resource,
                    refresh_token=lc.tokens["refresh_token"],
                ),
                expect=400,
            )
            pc.rpc("tools/list")
            events = command(a, admin, "connections", "trace", result["trace"])
            event = next(e for e in events if e["action"] == "admin_disconnect")
            assert event["actor"] == paul.id and event["subject"] == lea.id
            assert (
                event["permission"] == "admin:mcp.revoke" and event["details"]["grant_id"] == grant
            )
            print(
                "Revocation during a delegated call prevented return and refresh", result["trace"]
            )

            all_plan = command(a, admin, *revoke, "--all")
            assert all_plan["count"] == 1
            fresh = login(a.base, lea)
            command(a, admin, *revoke, "--all", "--confirm", all_plan["plan"], error="409")
            assert len(command(b, admin, *inventory)["grants"]) == 2
            for target in [("--user", lea.id), ("--policy", "pilot"), ("--client", "viewer")]:
                assert command(a, admin, *revoke, *target)["count"] == (
                    2 if target[0] == "--policy" else 1
                )
            permit("incident", sarah, "admin:mcp.revoke_all")
            target = ("--client", "viewer")
            plan = command(a, sarah, *revoke, *target)
            command(a, sarah, *revoke, "--user", paul.id, "--confirm", plan["plan"], error="409")
            result = command(a, sarah, *revoke, *target, "--confirm", plan["plan"])
            assert result["count"] == 1 and result["revoked"]
            pc.rpc("tools/list", status=401)
            fresh.rpc("tools/list")
            code = Client(a.base, "viewer").authorize(paul)
            plan = command(a, admin, *revoke, "--all")
            assert plan["count"] == 2 and not plan["revoked"]
            result = command(b, admin, *revoke, "--all", "--confirm", plan["plan"])
            assert result["count"] == 2 and result["revoked"]
            fresh.rpc("tools/list", status=401)
            fresh.send("/oauth/token", form=code, expect=400)
            assert not command(a, admin, *inventory)["grants"]
            events = command(a, admin, "connections", "trace", result["trace"])
            revoked = [e for e in events if e["action"] == "admin_disconnect"]
            assert len(revoked) == 2 and {e["subject"] for e in revoked} == {lea.id, paul.id}
            assert all(e["actor"] == admin.id and e["allowed"] for e in revoked)
            assert (
                sql("""SELECT count(*) FROM rootcx_system.governance_evidence
                WHERE kind='mcp.oauth' AND action IN ('inventory','preview','revoke')
                AND NOT allowed""")
                != "0"
            )
            print(
                "Stale plans rejected, targeted and tenant revocation including unused consent",
                result["trace"],
            )
            pages(a, admin, sql)
            b.stop()
            settings["clients"][-1].pop("metadata_document")
            b.env["GOVERUN_MCP_CLIENTS"] = json.dumps(settings["clients"][1:])
            b.start()
            discovery(b, ["mcp:read"], False)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run with Python assertions enabled")
    main()
