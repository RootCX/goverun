"""Exercise the native CLI against an isolated Core without a JS toolchain on PATH."""

import base64
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import struct
import subprocess
import termios
import time

from cluster import CLI, cluster
from people import Person


def setup(env, key):
    # A real terminal is needed to verify echo control, Unicode password limits,
    # QR fallback and repeated prompts. Only use the disposable tenant.
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 90, 0, 0))
    child = subprocess.Popen(
        [CLI, "setup", "--totp"], env=env, stdin=slave, stdout=slave, stderr=slave
    )
    os.close(slave)
    transcript = b""
    cursor = 0

    def read():
        nonlocal transcript
        ready, _, _ = select.select([master], [], [], 12)
        assert ready, "Timed out waiting for interactive setup"
        try:
            chunk = os.read(master, 8192)
        except OSError as exc:
            if exc.errno == errno.EIO:
                return False
            raise
        transcript += chunk
        return bool(chunk)

    def answer(prompt, value):
        nonlocal cursor
        needle = prompt.encode()
        while needle not in transcript[cursor:]:
            assert read(), f"Input closed while waiting for {prompt}"
        cursor = transcript.index(needle, cursor) + len(needle)
        # Allow the terminal driver to disable echo after displaying the prompt.
        time.sleep(0.06)
        os.write(master, (value + "\n").encode())

    admin = Person("admin@example.test")
    password = "café🔐abc"
    try:
        answer("Organization name: ", "")
        answer("Organization name: ", "Team")
        answer("Administrator email: ", " ")
        answer("Administrator email: ", admin.email)
        answer("Installation key [hidden]: ", key)
        password_prompt = "New password (8 characters minimum) [hidden]: "
        answer(password_prompt, "🦀" * 7)
        answer(password_prompt, "é" * 257)
        answer(password_prompt, "mismatch")
        answer("Confirm password [hidden]: ", "different")
        answer(password_prompt, password)
        answer("Confirm password [hidden]: ", password)
        answer("Enter for manual setup) [hidden]: ", "")
        assert b"Private setup key:" not in transcript
        answer("6-digit code from your app [hidden]: ", "12ab56")
        seed = re.search(rb"Private setup key: ([A-Z2-7]{32})", transcript)
        assert seed and b"Scan a QR code" in transcript and "█".encode() in transcript
        admin.seed = base64.b32decode(seed[1]).hex()
        code = admin.credentials()["code"]
        answer("6-digit code from your app [hidden]: ", code[:3] + " " + code[3:])
        while read():
            pass
        assert child.wait(timeout=10) == 0
        for marker in [
            "Use at least 8 characters", "Password is too long", "Passwords do not match",
            "Enter the 6 digits", "Signed in as " + admin.email,
        ]:
            assert marker.encode() in transcript, marker
        for secret in [key, "🦀", "é", "mismatch", "different", "12ab56", "otpauth://"]:
            assert secret.encode() not in transcript, "Unexpected sensitive output"
    finally:
        os.close(master)
        if child.poll() is None:
            child.kill()
            child.wait()
    return admin.email


def main():
    with cluster({}) as (core, _, key, _):
        # The child has no external commands available, including Node, Cargo and Bun.
        empty = core.path / "empty"
        empty.mkdir()
        common = dict(
            PATH=str(empty), TERM="xterm-256color",
            GOVERUN_SERVER=core.base.replace("localhost", "127.0.0.1"),
        )
        environments = [
            dict(common, HOME=str(core.path), GOVERUN_HOME=str(core.path / name))
            for name in ("admin", "member")
        ]

        def cli(*args, member=False, data=None, error=None):
            result = subprocess.run(
                [CLI, *args], env=environments[int(member)], input=json.dumps(data) if data else "",
                text=True, capture_output=True, timeout=30,
            )
            if error is not None:
                assert result.returncode == 1 and not result.stdout and error in result.stderr, result.stderr
                return
            assert result.returncode == 0, result.stderr
            if "--json" in args or "--stdin" in args:
                return json.loads(result.stdout)
            return result.stdout.strip()

        def staff(*args, **kwargs):
            return cli(*args, member=True, **kwargs)

        email = setup(environments[0], key)
        assert cli("whoami", "--json")["email"] == email
        assert len(cli("users", "--json")["users"]) == 1
        assert cli("ps", "--json") == []
        print("PASS real terminal, private password, QR code, manual TOTP and bootstrap")
        user = Person("member@example.test")
        cancelled = cli("users", "invite", user.email, "--json")["invitation"]
        cli("users", "cancel", user.email)
        staff("activate", "--stdin", data=dict(user.credentials(), seed=user.seed, token=cancelled), error="HTTP")
        key = cli("users", "invite", user.email, "--json")["invitation"]
        user = Person(user.email)
        enrollment = dict(user.credentials(), seed=user.seed, token=key)
        activation = staff("activate", "--stdin", data=enrollment)
        assert activation["recovery"] and Path(activation["session"]).stat().st_mode & 0o777 == 0o600
        staff("users", error="403")
        staff("ps", "--json", error="admin:workloads.read")
        staff("users", "audit", error="403")
        staff("users", "invite", "other@example.test", error="403")
        staff("login", "--stdin", data=dict(email=user.email, password=user.password, code="invalid"), error="401")
        # Use a fresh code without relying on the phase of a 30s TOTP window.
        login = user.credentials()
        staff("login", "--stdin", data=login)
        staff("login", "--stdin", data=login, error="401")
        assert staff("whoami", "--json")["email"] == user.email
        cli("roles", "create", "reviewers", "app:portal:invoke")
        cli("roles", "assign", "reviewers", user.email)
        assert any(row["name"] == "reviewers" for row in cli("roles", "--json"))
        cli("roles", "revoke", "reviewers", user.email)
        cli("users", "disable", user.email)
        staff("whoami", error="HTTP")
        cli("users", "enable", user.email)
        staff("whoami", error="HTTP")
        print("PASS invitations, roles, TOTP replay, disable and re-enable with invalidated session")

        reset = Person(user.email)
        lost = dict(reset.credentials(), seed=reset.seed, recovery=activation["recovery"], currentPassword=user.password)
        rotated = staff("recover", "--stdin", "--lost-authenticator", data=lost)
        assert rotated["recovery"] and rotated["recovery"] != lost["recovery"]
        staff("logout")
        staff("whoami", error="Sign in")
        staff("login", "--stdin", data=reset.credentials())
        updated = Person(user.email)
        current = reset.credentials()["code"]
        changed = staff("recover", "--stdin", data=dict(
            updated.credentials(), seed=updated.seed, currentCode=current, recovery=rotated["recovery"]
        ))
        assert changed["recovery"] and changed["recovery"] != rotated["recovery"]
        events = cli("users", "audit", "--json")
        for action in ["invite", "activate", "disable", "recover", "logout"]:
            assert any(row["action"] == action and row["account"] == user.email and row["allowed"] for row in events), action
        for secret in [activation["recovery"], user.password, user.seed, key]:
            assert secret not in json.dumps(events), "Sensitive account data in audit"
        print("PASS logout, both recovery paths, rotation and account audit")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run with Python assertions enabled")
    main()
