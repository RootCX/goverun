"""Private TLS recipient for the local Compose test. No host ports."""
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import ssl


class Receiver(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert "Cookie" not in self.headers and "Authorization" not in self.headers
        print(json.dumps([self.path, self.headers["idempotency-key"], data]), flush=True)
        if self.path == "/drop":
            self.close_connection = True
            return
        if self.path == "/redirect":
            self.send_response(307)
            self.send_header("Location", "https://recipient/forbidden")
        else:
            self.send_response(204)
        self.end_headers()


server = HTTPServer(("0.0.0.0", 443), Receiver)
tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
tls.load_cert_chain("/fixture/ca.pem", "/fixture/recipient.key")
server.socket = tls.wrap_socket(server.socket, server_side=True)
server.serve_forever()
