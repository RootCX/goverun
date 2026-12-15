"""Use a private Traefik listener and two isolated HTTPS origins, with per-run TLS pins."""

import base64
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path
from profile import Profile
from uuid import uuid4

from verify import TENANTS

state = Path(sys.argv[1])
edge = Profile(state, "edge")
run = uuid4().hex[:8]
actors = []
pins = []
for ns in TENANTS:
    p = Profile(state, ns)
    public = subprocess.check_output(
        ["openssl", "x509", "-in", str(p.private / "web-cert.crt"), "-noout", "-pubkey"]
    )
    der = subprocess.check_output(["openssl", "pkey", "-pubin", "-outform", "DER"], input=public)
    pins.append(base64.b64encode(hashlib.sha256(der).digest()).decode())
    admin = p.t.operator_token()
    for name in ("lea", "paul"):
        actor = p.t.invite(name + run, admin)
        email = name + run + "@poc.invalid"
        token = actor["accessToken"]
        path = "/api/v1/apps/tasks/web-session"
        assert p.t.api_response(path, {}, token)[0] == 403
        p.t.api("/api/v1/roles/assign", {"userId": actor["user"]["id"], "role": "web-edit"}, admin)
        link = p.t.api(path, {}, token)["url"]
        assert link.startswith("https://tasks." + ns[-1] + ".apps.test/.goverun/login#")
        actors.append({"link": link, "email": email})
with subprocess.Popen(
    edge.k + ["port-forward", "--address=127.0.0.1", "deploy/traefik", ":8443"],
    stdout=subprocess.PIPE,
    stderr=subprocess.STDOUT,
    text=True,
) as tunnel:
    try:
        port = int(re.search(r"127[.]0[.]0[.]1:(\d+)", tunnel.stdout.readline())[1])
        subprocess.run(
            ["node", str(Path(__file__).with_name("enterprise.cjs"))],
            input=json.dumps({"port": port, "pins": pins, "actors": actors, "id": run}),
            text=True,
            check=True,
        )
    finally:
        tunnel.terminate()
for ns in TENANTS:
    p = Profile(state, ns)
    rows = p.t.sql(f"""SELECT count(*) FROM tasks.tasks t JOIN rootcx_system.users u ON t.owner_id=u.id
        WHERE title LIKE 'approval-{run}-%' AND done AND email IN ('lea{run}@poc.invalid','paul{run}@poc.invalid')""")
    assert rows == "2"
(state / "web-ha.json").write_text(
    json.dumps(
        {
            "origins": 2,
            "users": 4,
            "session_replay_denied": 4,
            "signed_out_denied": 4,
            "server_actions": 8,
            "verified_ssr_responses": 4,
            "db_rows_checked": 4,
        },
        indent=2,
    )
)
