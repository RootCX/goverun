"""Only inference is simulated. The fixture has no access to the tenant."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Event, Thread


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        state = self.server
        raw = self.rfile.read(int(self.headers["content-length"]))
        assert self.path == "/v1/responses"
        assert not self.headers.get("Authorization")
        assert not any(
            key in raw
            for key in [b"private", b"@example", b"owner_id", b"mandate", b"receipt", b"Bearer"]
        )
        req = json.loads(raw)
        assert req["store"] is False
        finance = req["model"] == "finance"
        name = "invoke_agent" if finance else "list_own"
        args = {"agent": "travel"} if finance else {"operation": "expenses"}
        if not finance and state.resource is not None:
            name, args = "inspect_resource", state.resource
        assert [x["name"] for x in req["tools"]] == [name]
        item = {
            "type": "function_call",
            "call_id": "c",
            "name": name,
            "arguments": json.dumps(args),
        }
        if not finance and state.mode == "escalate":
            item["name"] = "create_own"
        elif not finance and state.mode == "spoof":
            item["arguments"] = json.dumps(dict(args, user="lea"))
        elif len(req["input"]) > 1:
            output = req["input"][-1]
            assert output["type"] == "function_call_output" and output["call_id"] == "c"
            result = json.loads(output["output"])
            if finance:
                text = result["outcome"]
                assert set(result) == {"outcome"}
                assert text in state.outcomes.values() if state.outcomes else text == "compliant"
                if state.finance_outcome:
                    text = state.finance_outcome
            else:
                state.returned.append(result)
                text = (
                    state.outcomes[result["records"][0]["amount"]] if state.outcomes else "compliant"
                )
            if state.mode != "duplicate":
                if state.mode == "free_text":
                    text = "unapproved reply"
                item = {
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": text}],
                }
        if not finance and state.mode == "pause":
            state.entered.set()
            assert state.resume.wait(20)
        payload = json.dumps({"status": "completed", "output": [item]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


class TestServer(ThreadingHTTPServer):
    request_queue_size = 128

    def handle_error(self, request, client_address):
        self.failed = True
        super().handle_error(request, client_address)


@contextmanager
def inference():
    with TestServer(("127.0.0.1", 0), Handler) as server:
        server.failed = False
        server.returned = []
        server.outcomes = {}
        server.finance_outcome = None
        server.resource = None
        server.entered, server.resume = Event(), Event()
        server.mode = "normal"
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.resume.set()
            server.shutdown()
            thread.join()
        assert not server.failed, "The model fixture failed while serving a request"
