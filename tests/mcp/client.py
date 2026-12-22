"""Protocol driver for the native-account MCP qualification. No stored user profile."""

import base64
import hashlib
import http.cookiejar
import json
import re
import secrets
from urllib import parse, request, error


class NoRedirect(request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


class Client:
    timeout = 70

    def __init__(self, base, client_id="qualification", resource=None):
        self.base = base
        self.client = client_id
        self.resource = resource or base + "/mcp"
        self.http = request.build_opener(
            request.ProxyHandler({}),
            NoRedirect,
            request.HTTPCookieProcessor(http.cookiejar.CookieJar()),
        )
        self.verifier = secrets.token_urlsafe(42)
        self.redirect = "http://127.0.0.1:19876/callback"
        self.state = secrets.token_urlsafe(20)

    def send(self, path, *, form=None, body=None, bearer=None, expect=200):
        headers = {"Accept": "application/json, text/event-stream"}
        payload = None
        if form is not None:
            payload = parse.urlencode(form).encode()
            headers.update(
                {"Origin": self.base, "Content-Type": "application/x-www-form-urlencoded"}
            )
        if body is not None:
            payload = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        if bearer:
            headers["Authorization"] = "Bearer " + bearer
        try:
            response = self.http.open(
                request.Request(self.base + path, payload, headers), timeout=self.timeout
            )
        except error.HTTPError as ex:
            response = ex
        with response:
            data = response.read()
            if response.status != expect:
                raise AssertionError((path.split("?")[0], response.status, expect))
            return response.headers, data

    def begin(self, scope="mcp:read"):
        challenge = (
            base64.urlsafe_b64encode(hashlib.sha256(self.verifier.encode()).digest())
            .decode()
            .rstrip("=")
        )
        fields = dict(
            client_id=self.client,
            resource=self.resource,
            redirect_uri=self.redirect,
            response_type="code",
            scope=scope,
            code_challenge_method="S256",
            code_challenge=challenge,
            state=self.state,
        )
        return self.send("/oauth/authorize?" + parse.urlencode(fields))[1]

    def authorize(self, person, scope="mcp:read", decision="allow", denied=False):
        def csrf(html):
            match = re.search(rb'name="csrf" value="([^"]+)"', html)
            assert match
            return match.group(1).decode()

        page = self.begin(scope)
        login = dict(person.credentials(), csrf=csrf(page))
        consent = self.send("/oauth/login", form=login)[1]
        headers, _ = self.send(
            "/oauth/consent", form=dict(csrf=csrf(consent), decision=decision), expect=303
        )
        target = parse.urlsplit(headers["Location"])
        assert target._replace(query="").geturl() == self.redirect
        q = parse.parse_qs(target.query)
        assert q["state"] == [self.state] and q["iss"] == [self.resource.removesuffix("/mcp")]
        if decision == "deny" or denied:
            assert "code" not in q and q["error"] == ["access_denied"]
            return None
        return dict(
            client_id=self.client,
            grant_type="authorization_code",
            code_verifier=self.verifier,
            code=q["code"][0],
            resource=self.resource,
            redirect_uri=self.redirect,
        )

    def exchange(self, fields):
        self.tokens = json.loads(self.send("/oauth/token", form=fields)[1])
        return self.tokens

    def connect(self, person, scope="mcp:read"):
        return self.exchange(self.authorize(person, scope))

    def rpc(self, method, params=None, bearer=None, status=200):
        body = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params or {}}
        headers, data = self.send(
            "/mcp", body=body, bearer=bearer or self.tokens["access_token"], expect=status
        )
        self.trace = headers.get("x-goverun-trace", headers.get("x-rootcx-trace"))
        if status != 200:
            return None
        if data.startswith(b"data:") or data.startswith(b"event:"):
            data = next(line[5:].strip() for line in data.splitlines() if line.startswith(b"data:"))
        return json.loads(data)

    def expect_write_challenge(self, name, args):
        headers, _ = self.send(
            "/mcp",
            body=dict(jsonrpc="2.0", id=1, method="tools/call", params=dict(name=name, arguments=args)),
            bearer=self.tokens["access_token"],
            expect=403,
        )
        challenge = headers["WWW-Authenticate"]
        assert challenge.startswith("Bearer ") and 'error="insufficient_scope"' in challenge
        assert 'scope="mcp:read mcp:write"' in challenge
        assert '/.well-known/oauth-protected-resource/mcp"' in challenge
        assert headers["Cache-Control"] == "no-store"

    def call(self, name, args, allowed=True):
        reply = self.rpc("tools/call", {"name": name, "arguments": args})
        if not allowed:
            assert "error" in reply or reply.get("result", {}).get("isError"), name
            return None
        result = reply.get("result", {})
        assert result and not result.get("isError"), (
            name,
            reply.get("error"),
            result.get("content"),
        )
        return result["structuredContent"]["result"]
