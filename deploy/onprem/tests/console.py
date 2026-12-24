"""Exercise the CLI against two disposable kind tenants after the app fixtures."""
from contextlib import contextmanager
import ipaddress
import json
import os
from pathlib import Path
import selectors
import subprocess
import sys
from uuid import uuid4

from profile import Profile, ROOT


def enable_live(p):
    def get(resource, *args):
        return json.loads(subprocess.check_output(
            p.base + ["-n", "default", "get", resource, *args, "-o", "json"]))

    def destination(host, port):
        ip = ipaddress.ip_address(host)
        return {"cidr": f"{ip}/{ip.max_prefixlen}", "port": port}

    server = get("svc", "kubernetes")
    destinations = [destination(server["spec"]["clusterIP"], 443)]
    for page in get("endpointslices", "-l", "kubernetes.io/service-name=kubernetes")["items"]:
        for endpoint in page["endpoints"]:
            destinations.extend(destination(ip, page["ports"][0]["port"]) for ip in endpoint["addresses"])
    values = {"console": {"live": True, "logs": True, "apiServer": destinations}}
    subprocess.run(p.h + ["upgrade", "rootcx", str(p.tenant_chart), "--reuse-values",
                          "-f", "-", "--wait", "--timeout", "4m"],
                   input=json.dumps(values), text=True, check=True)


@contextmanager
def forward(p):
    proc = subprocess.Popen(p.k + ["port-forward", "deployment/core", "--address=127.0.0.1", ":9100"],
                            text=True, stdout=subprocess.PIPE)
    try:
        with selectors.DefaultSelector() as selector:
            selector.register(proc.stdout, selectors.EVENT_READ)
            assert selector.select(15), "Core port forward timed out"
        line = proc.stdout.readline()
        assert line.startswith("Forwarding from 127.0.0.1:")
        yield "http://" + line.split()[2]
    finally:
        proc.terminate()
        proc.wait(timeout=10)


def verify(state, cli):
    a, b = [Profile(state, "rootcx-poc-" + suffix) for suffix in ("a", "b")]
    for settings in ["console.live=true", "console.logs=true",
                     "console.live=true,console.apiServer[0].cidr=0.0.0.0/0,console.apiServer[0].port=443"]:
        rendered = subprocess.run(["helm", "template", "console-test", str(a.tenant_chart),
                                   "--set", "localImages=true,coreImage=core:1,connectorImage=connector:1," + settings],
                                  capture_output=True, text=True)
        assert rendered.returncode and ("console." in rendered.stderr or "API server IP" in rendered.stderr)
    enable_live(a)
    for verb, resource, ns, expected in [
        ("list", "deployments.apps", a.ns, "yes"), ("get", "pods/log", a.ns, "yes"),
        ("get", "secrets", a.ns, "no"), ("create", "pods/exec", a.ns, "no"),
        ("list", "deployments.apps", b.ns, "no"), ("get", "pods/log", b.ns, "no"),
    ]:
        kind, _, subresource = resource.partition("/")
        answer = subprocess.run(a.base + ["auth", "can-i", verb, kind, "--subresource=" + subresource, "-n", ns,
                                "--as=system:serviceaccount:" + a.ns + ":goverun-console"],
                                capture_output=True, text=True)
        assert answer.stdout.strip() == expected, (verb, resource, ns)
    print("Namespace RBAC passed", flush=True)

    admin = a.refresh_token().read_text()
    other = b.refresh_token().read_text()
    name = "console-" + uuid4().hex[:8]
    account = a.t.invite(name, admin)
    uid, token = account["user"]["id"], account["accessToken"]
    email = name + "@poc.invalid"
    with forward(a) as server, forward(b) as second:
        def env(auth, target):
            return {"PATH": os.environ["PATH"], "GOVERUN_SERVER": target,
                    "GOVERUN_TOKEN": auth, "GOVERUN_HOME": str(a.private / "cli")}

        def run(*args, auth=admin, target=server, error=None):
            cmd = [*cli, *args]
            if not error and args[0] != "logs":
                cmd.append("--json")
            reply = subprocess.run(cmd, text=True, capture_output=True, timeout=20, env=env(auth, target))
            assert auth not in reply.stderr + reply.stdout
            if error:
                assert reply.returncode and not reply.stdout and error in reply.stderr, (args, reply.stderr)
            else:
                assert not reply.returncode, (args, reply.stderr)
                return reply.stdout if args[0] == "logs" else json.loads(reply.stdout)

        apps = {row["app"]: row for row in run("ps")}
        assert {"expenses", "procurement"} <= apps.keys()
        assert not any(key == "core" or key.startswith("wf-") for key in apps)
        assert apps["expenses"]["status"] == "running" and apps["expenses"]["replicas"]["ready"] == 1
        assert any(t["name"] == "notes" and t["enforced"] for t in run("describe", "expenses")["tables"])
        run("ps", target=second, error="401")
        run("ps", auth=other, error="401")
        assert run("describe", "procurement", auth=other, target=second)["status"] == "registered"
        run("logs", "procurement", auth=other, target=second, error="409")
        run("describe", "unknown", error="404")
        print("Inventory, registration and tenant separation passed", flush=True)

        def role(action, role):
            a.t.api("/api/v1/roles/" + action, {"role": role, "userId": uid}, admin)

        role("assign", "pooled-expenses-edit")
        for cmd in ["ps", "describe", "access", "logs", "audit"]:
            run(cmd, *([] if cmd == "ps" else ["expenses"]), auth=token, error="403")
        a.t.api("/api/v1/roles", {"name": name, "permissions": [
            "admin:workloads.read:expenses", "admin:workloads.logs:expenses"]}, admin)
        role("assign", name)
        assert run("describe", "expenses", auth=token)["registered"]
        for args in [("ps",), ("describe", "procurement"), ("logs", "procurement"),
                     ("access", "expenses"), ("audit", "expenses")]:
            run(*args, auth=token, error="403")
        info, = run("access", "expenses", "--user", email)["users"]
        assert info["invoke"] and "notes.update.own" in info["grants"]
        print("App grants and scoped console permissions passed", flush=True)

        row = a.t.api("/api/v1/apps/expenses/collections/notes", {
            "owner_id": uid, "note_no": name, "tenant": a.ns, "body": "before"}, admin)
        path = "/api/v1/native/pooled/expenses/op"
        assert a.t.api(path, {"op": "update", "target": row["id"], "value": "private-body"}, token)["changed"] == 1
        writes = run("audit", "expenses", "--user", email, "--changes", "--since", "1h")
        assert writes[0]["details"]["record_id"] == row["id"] and writes[0]["actor"] == uid
        assert "private-body" not in json.dumps(writes)
        assert run("audit", "expenses", "--trace", writes[0]["trace"])
        assert run("audit", "expenses", "--denied", "--user", uid)
        print("Committed ORM write, trace, denial and audit projection passed", flush=True)

        # The fixture logs an ORM error on invalid input. No log content goes into the test report.
        assert a.t.api_response(path, {"op": "update", "target": "invalid"}, token)[0] == 503
        assert "ORM error:" in run("logs", "expenses", "-n", "5", auth=token)
        follower = subprocess.Popen([*cli, "logs", "expenses", "-n", "1", "-f"],
                                    env=env(token, server), stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        try:
            with selectors.DefaultSelector() as selector:
                selector.register(follower.stdout, selectors.EVENT_READ)
                assert selector.select(15) and follower.stdout.readline()
            role("revoke", name)
            _, error = follower.communicate(timeout=18)
            assert follower.returncode and b"HTTP 403" in error
        finally:
            if follower.poll() is None:
                follower.terminate()
                follower.wait(timeout=10)
        run("describe", "expenses", auth=token, error="403")
        print("Log tail and revocation during follow passed")


if __name__ == "__main__":
    verify(Path(sys.argv[1]), sys.argv[2:] or [os.environ.get("GOVERUN_TEST_CLI", str(ROOT / "target/debug/goverun"))])
