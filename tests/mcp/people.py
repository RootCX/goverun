"""Disposable native accounts exercised through the real enrollment API."""

import base64
import hashlib
import hmac
import json
import secrets
import struct
import time
from urllib.request import Request, urlopen


def request(origin, path, data=None, token=None, method=None):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = "Bearer " + token
    body = json.dumps(data).encode() if data is not None else None
    with urlopen(
        Request(origin + path, data=body, headers=headers, method=method), timeout=15
    ) as result:
        return json.loads(result.read() or b"null")


class Person:
    def __init__(self, email):
        self.email = email
        self.password = secrets.token_urlsafe(27)
        self.seed = secrets.token_hex(20)
        self.step = 0

    def wait_for_code(self):
        while self.step >= int(time.time()) // 30 + 1:
            time.sleep(0.25)

    def credentials(self):
        self.wait_for_code()
        # A previous-window code can expire while a busy Core verifies the password.
        self.step = max(self.step + 1, int(time.time()) // 30)
        step = self.step
        mac = hmac.digest(bytes.fromhex(self.seed), struct.pack(">Q", step), hashlib.sha1)
        value = struct.unpack_from(">I", mac, mac[-1] & 15)[0] & 0x7FFFFFFF
        return dict(email=self.email, password=self.password, code=f"{value % 1000000:06}")

    def enroll(self, origin, key, first=False):
        data = dict(self.credentials(), seed=self.seed, token=key)
        if first:
            data["organization"] = "MCP qualification"
        path = "/api/v1/auth/native/" + ("bootstrap" if first else "activate")
        self.access = request(origin, path, data)["accessToken"]
        payload = self.access.split(".")[1]
        self.id = json.loads(base64.urlsafe_b64decode(payload + "==="))["sub"]

    def invite(self, origin, email):
        issued = request(origin, "/api/v1/accounts/invite", {"email": email}, self.access)
        person = Person(email)
        person.enroll(origin, issued["invitation"])
        return person
