"""Operator access to one explicitly selected synthetic tenant."""
import hashlib
import re
import json
import secrets
import subprocess
from urllib.parse import parse_qs, urlsplit

# Credentials flow on stdin. The API is contacted over loopback in the trusted Core pod.
_REQUEST = """
import json, sys, urllib.request
from urllib.error import HTTPError
path, body, token, method = json.load(sys.stdin)
headers = {'Content-Type': 'application/json'}
if token:
    headers['Authorization'] = 'Bearer ' + token
request = urllib.request.Request('http://127.0.0.1:9100' + path,
    data=json.dumps(body).encode() if body is not None else None, headers=headers, method=method)
try:
    response = urllib.request.urlopen(request, timeout=15)
except HTTPError as exc:
    response = exc
with response:
    if response.headers.get_content_type() == "text/event-stream":
        event = None
        for line in response:
            line = line.decode().strip()
            if line.startswith("event:"):
                event = line[6:].strip()
            elif line.startswith("data:") and event in ("done", "error"):
                value = json.loads(line[5:])
                break
        else:
            raise RuntimeError("Core agent stream ended without a result")
    else:
        value = json.loads(response.read())
    print(json.dumps([response.status, value]))
"""


class Tenant:
    def __init__(self, kubectl):
        self.kubectl = kubectl

    def sql(self, sql):
        if not hasattr(self, "_cnpg"):
            svc = json.loads(subprocess.check_output(self.kubectl + ["get","svc","postgres","-o","json"]))
            self._cnpg = svc["spec"]["selector"].get("cnpg.io/cluster") == "pg"
        if self._cnpg:
            primary = subprocess.check_output(self.kubectl + ["get","clusters.postgresql.cnpg.io","pg","-o",
                "jsonpath={.status.currentPrimary}"], text=True).strip()
            if not re.fullmatch(r"pg-[1-9][0-9]*", primary):
                raise RuntimeError("No current primary")
            return subprocess.check_output(self.kubectl + ["exec","-i",primary,"-c","postgres","--","psql",
                "-XqAt","-v","ON_ERROR_STOP=1","-U","postgres","-d","rootcx"],
                input="SET ROLE rootcx;\n"+sql, text=True, timeout=40).strip()
        return subprocess.check_output(self.kubectl + ["exec", "-i", "deploy/postgres", "--",
            "sh", "-ec", 'PGPASSWORD="$POSTGRES_PASSWORD" exec psql -XqAt -v ON_ERROR_STOP=1 -h /tmp -U rootcx -d rootcx'],
            input=sql, text=True, timeout=40).strip()

    def api(self, path, body=None, token=None, *, method=None):
        status, value = self.api_response(path, body, token, method=method)
        if not 200 <= status < 300:
            raise RuntimeError(f"Core returned HTTP {status} for {path}")
        return value

    def api_response(self, path, body=None, token=None, *, method=None):
        output = subprocess.check_output(self.kubectl + ["exec", "-i", "deploy/core", "-c",
            "sql-gateway", "--", "python3", "-c", _REQUEST],
            input=json.dumps([path, body, token, method]), text=True, timeout=25)
        return json.loads(output)

    def operator_token(self):
        # The local test operator can provision the first admin. Exchange a one-use
        # invite at Core so its signing key never leaves the Core container.
        raw = secrets.token_urlsafe(32)
        digest = hashlib.sha256(raw.encode()).hexdigest()
        self.sql(f"""
            INSERT INTO rootcx_system.magic_link_tokens(token_hash, email, roles, created_by, expires_at)
            VALUES (decode('{digest}','hex'), 'operator@poc.invalid', ARRAY['admin'],
                    '00000000-0000-0000-0000-000000000001', now() + interval '1 minute');
        """)
        return self.api("/api/v1/auth/magic-link/consume", {"token": raw})["accessToken"]

    def invite(self, actor, token):
        invitation = self.api("/api/v1/auth/magic-link/generate", {"email": f"{actor}@poc.invalid"}, token)
        raw = parse_qs(urlsplit(invitation["magicLinkUrl"]).query)["token"][0]
        return self.api("/api/v1/auth/magic-link/consume", {"token": raw})
