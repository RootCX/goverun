"""Offline agent. Only the trusted RootCX adapter can call this workload."""
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Agent(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/step":
            return self.send_error(404)
        size = int(self.headers.get("Content-Length", "0"))
        if not 0 < size <= 128:
            return self.send_error(400)
        instruction = json.loads(self.rfile.read(size))
        self.send_response(204 if instruction == {"intent": "review_expense"} else 409)
        self.end_headers()


ThreadingHTTPServer(("0.0.0.0", 8081), Agent).serve_forever()
