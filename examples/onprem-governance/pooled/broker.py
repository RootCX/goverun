"""Local native-ORM ingress fixture in the tenant Core pod. No signing material goes to the apps."""
import base64
import hashlib
import hmac
import http.client
import json
import os
import socket
import ssl
import time
import uuid
from pathlib import Path
from server import Handler, Server

APPS = {"expenses", "procurement", "support"}
OPS = {"list", "write", "rollback", "unbound", "unbound-write", "fault"}
TLS = ssl.create_default_context(cafile="/identity/ca.crt")
TLS.load_cert_chain("/identity/tls.crt", "/identity/tls.key")
KEY = Path("/identity/signing_key").read_bytes()


class Broker(Handler):
    def do_POST(self):
        trace = str(uuid.uuid4())
        app = self.path.removeprefix("/")
        if app not in APPS:
            return self.reply(404)
        length = int(self.headers.get("Content-Length", "0"))
        if not 0 < length <= 2048:
            return self.reply(400)
        auth = http.client.HTTPConnection("127.0.0.1", 9100, timeout=10)
        relay = http.client.HTTPConnection("localhost", timeout=20)
        try:
            op = json.loads(self.rfile.read(length))
            if op.get("op") not in OPS or op.keys() - {"op", "target", "value"}:
                return self.reply(400)
            token = self.headers.get("Authorization", "")
            auth.request("GET", "/api/v1/auth/me", headers={"Authorization": token})
            identity = auth.getresponse()
            if identity.status != 200:
                return self.reply(identity.status, b"{}")
            actor = str(uuid.UUID(json.load(identity)["id"]))
            payload = token.split(".")[1]
            jwt_exp = json.loads(base64.urlsafe_b64decode(payload + "=" * (-len(payload) % 4)))["exp"]
            deadline = min(int(time.time()) + 60, int(jwt_exp))
            message = "|".join((os.environ["TENANT"], app, actor, str(deadline), trace))
            ticket = message + "|" + hmac.new(KEY, message.encode(), hashlib.sha256).hexdigest()
            host = os.environ[("NOTES" if app == "expenses" else app.upper()) + "_POOL_SERVICE_HOST"]
            relay.sock = TLS.wrap_socket(socket.create_connection((host,8443), timeout=20),
                                         server_hostname="pool-" + app + ".workload.invalid")
            relay.request("POST", "/op", json.dumps({**op, "ticket": ticket}),
                          {"Content-Type": "application/json"})
            response = relay.getresponse()
            self.reply(response.status, response.read(), trace)
        except (ValueError, KeyError, OSError, http.client.HTTPException):
            self.reply(503, b"{}")
        finally:
            auth.close()
            relay.close()


if __name__ == "__main__":
    Server(("127.0.0.1", 9300), Broker).serve_forever()
