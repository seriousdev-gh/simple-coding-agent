"""Mock OpenAI-compatible server for myharness E2E smoke (vLLM style).

Stateful script per /v1/chat/completions call:
  1st request  -> assistant text + tool_call(write hello.txt)
  2nd request  (after tool result) -> plain text stop
Streams SSE chunks in OpenAI format, terminating with data: [DONE].
"""
import json
import itertools
from http.server import BaseHTTPRequestHandler, HTTPServer

counter = itertools.count()

TOOL_CALL_ARGS = json.dumps({"path": "hello.txt", "content": "written by mock agent\n"})
TODO_INIT_ARGS = json.dumps({"op": "init", "items": ["step one", "step two"]})


class H(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def _json(self, obj):
        body = json.dumps(obj).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path.startswith("/v1/models"):
            self._json({
                "object": "list",
                "data": [{
                    "id": "mock-model",
                    "object": "model",
                    "created": 1,
                    "owned_by": "mock",
                    "max_model_len": 32768,
                }],
            })
        else:
            self.send_error(404)

    def do_POST(self):
        if not self.path.startswith("/v1/chat/completions"):
            self.send_error(404)
            return
        n = int(self.headers.get("Content-Length", 0))
        req = json.loads(self.rfile.read(n))
        # Decide scripted turn by how many tool results are already present.
        tool_results = sum(1 for m in req["messages"] if m.get("role") == "tool")
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()

        def chunk(delta, finish=None):
            return {
                "id": "chatcmpl-mock",
                "object": "chat.completion.chunk",
                "created": 1,
                "model": "mock-model",
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            }

        def send(obj):
            self.wfile.write(f"data: {json.dumps(obj)}\n\n".encode())
            self.wfile.flush()

        send({"choices": [{"index": 0, "delta": {"role": "assistant", "content": ""}, "finish_reason": None}]})
        if tool_results == 0:
            for piece in ["Sure, ", "writing the file ", "now."]:
                send(chunk({"content": piece}))
            send(chunk({"tool_calls": [{"index": 0, "id": "call_mock1", "type": "function",
                                        "function": {"name": "write", "arguments": ""}}]}))
            for i in range(0, len(TOOL_CALL_ARGS), 16):
                send(chunk({"tool_calls": [{"index": 0, "function": {"arguments": TOOL_CALL_ARGS[i:i+16]}}]}))
            send(chunk({}, finish="tool_calls"))
        elif tool_results == 1:
            send(chunk({"content": "Tracking the work."}))
            send(chunk({"tool_calls": [{"index": 0, "id": "call_mock2", "type": "function",
                                        "function": {"name": "todo", "arguments": ""}}]}))
            for i in range(0, len(TODO_INIT_ARGS), 16):
                send(chunk({"tool_calls": [{"index": 0, "function": {"arguments": TODO_INIT_ARGS[i:i+16]}}]}))
            send(chunk({}, finish="tool_calls"))
        else:
            for piece in ["Done. ", "The file was written ", "by the tool."]:
                send(chunk({"content": piece}))
            send(chunk({}, finish="stop"))
        # usage chunk
        self.wfile.write(("data: " + json.dumps({
            "id": "chatcmpl-mock", "object": "chat.completion.chunk", "created": 1, "model": "mock-model",
            "choices": [], "usage": {"prompt_tokens": 123, "completion_tokens": 45, "total_tokens": 168},
        }) + "\n\n").encode())
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


if __name__ == "__main__":
    HTTPServer(("127.0.0.1", 8999), H).serve_forever()
