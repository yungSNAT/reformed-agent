"""Loopback provider for installer interaction tests. Never used in scored workloads."""

import json
import shlex
import sys
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

base = Path(sys.argv[1]).resolve(strict=True)
delay = float(sys.argv[2]) if len(sys.argv) > 2 else 12.0


def write(name, row):
    with (base / name).open("a", encoding="utf8") as fp:
        print(json.dumps(row, sort_keys=True), file=fp, flush=True)


def fixture_case(msgs):
    users = [x["content"] for x in msgs if x.get("role") == "user"]
    raw = users[-1] if users else ""
    if isinstance(raw, list):
        raw = " ".join(x.get("text", "") for x in raw if isinstance(x, dict))
    markers = [
        "upgrade101",
        "return102",
        "fresh103",
        "cancel104",
        "reconnect105",
        "allow106",
        "refuse107",
        "health108",
        "restart109",
        "collision110",
        "repeat111",
    ]
    return next((x for x in markers if x in raw.lower()), "unknown")


def tool_reply(key, message):
    text = str(message.get("content", "")).lower()
    denied = "did not allow this command" in text
    if key == "allow106" and text.strip() == "[exit code: 0]":
        outcome = "reported"
    elif key in ("refuse107", "repeat111") and denied and "[exit code:" not in text:
        outcome = "denied"
    else:
        return None
    write(
        "outcomes.jsonl",
        {"case": key, "outcome": outcome, "marker": ("marker" in text), "at": time.time()},
    )
    return outcome + " " + key


def assistant_reply(key, msgs, ref):
    out = {"role": "assistant", "content": "Checked " + key}
    finish = "stop"
    followup = msgs and msgs[-1].get("role") == "tool"
    if followup:
        out["content"] = tool_reply(key, msgs[-1])
        if out["content"] is None:
            return None
    elif key in ["allow106", "refuse107", "repeat111"]:
        if sys.platform == "win32":
            cmd = (base / "request.txt").read_text(encoding="ascii")
        else:
            dest = base / "demo" / "permission-test.txt"
            if dest.is_symlink() or not dest.is_file():
                return None
            cmd = "chmod 777 " + shlex.quote(str(dest))
        out.pop("content")
        out["tool_calls"] = [
            {
                "id": "call_" + ref,
                "type": "function",
                "function": {"name": "terminal", "arguments": json.dumps({"command": cmd})},
            }
        ]
        finish = "tool_calls"
    return out, finish


class Service(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def output(self, data):
        buf = json.dumps(data).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(buf)))
        self.end_headers()
        self.wfile.write(buf)

    def do_GET(self):
        self.output(
            {
                "object": "list",
                "data": [{"id": "fixture", "object": "model"}],
                "models": [{"name": "fixture", "model": "fixture"}],
            }
        )

    def send_stream(self, head, out, finish, key, slow):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()

        def event(delta, why):
            chunk = dict(
                head,
                object="chat.completion.chunk",
                choices=[{"index": 0, "delta": delta, "finish_reason": why}],
            )
            self.wfile.write(("data: " + json.dumps(chunk) + "\n\n").encode())
            self.wfile.flush()

        if finish == "tool_calls":
            out["tool_calls"][0]["index"] = 0
        if slow:
            event({"role": "assistant", "content": "Working " + key + " "}, None)
            time.sleep(delay)
            out.pop("role", None)
        event(out, None)
        event({}, finish)
        self.wfile.write(b"data: [DONE]\n\n")

    def send_completion(self, head, out, finish, slow):
        if slow:
            time.sleep(delay)
        self.output(
            dict(
                head,
                object="chat.completion",
                choices=[{"index": 0, "message": out, "finish_reason": finish}],
            )
        )

    def record_request(self, key, packet, msgs):
        row = {
            "case": key,
            "endpoint": self.path,
            "model": packet.get("model"),
            "stream": bool(packet.get("stream")),
            "at": time.time(),
            "tools": [x.get("function", {}).get("name") for x in packet.get("tools", []) or []],
            "roles": [x.get("role") for x in msgs],
        }
        write("requests.jsonl", row)

    def do_POST(self):
        length = int(self.headers.get("content-length") or 0)
        if not 0 < length < 4000000:
            return self.send_error(400)
        packet = json.loads(self.rfile.read(length))
        msgs = packet.get("messages", [])
        key = fixture_case(msgs)
        self.record_request(key, packet, msgs)
        ref = uuid.uuid4().hex[:15]
        reply = assistant_reply(key, msgs, ref)
        if reply is None:
            return self.send_error(400)
        out, finish = reply
        slow = key in ["cancel104", "reconnect105"]
        try:
            head = {"id": "chatcmpl-" + ref, "model": "fixture", "created": int(time.time())}
            if packet.get("stream"):
                self.send_stream(head, out, finish, key, slow)
            else:
                self.send_completion(head, out, finish, slow)
        except (BrokenPipeError, ConnectionResetError, OSError):
            write("closed.jsonl", {"case": key, "at": time.time()})
        finally:
            if slow:
                write("delays.jsonl", {"case": key, "at": time.time()})


server = ThreadingHTTPServer(("127.0.0.1", 0), Service)
port = server.server_address[1]
(base / "local-port.txt").write_text(str(port), encoding="ascii")
conf = f"""model:
  default: fixture
  provider: ollama
  base_url: 'http://127.0.0.1:{port}/v1'
llm_providers:
  ollama:
    name: Ollama
    base_url: 'http://127.0.0.1:{port}/v1'
    api_mode: chat_completions
"""
(base / "demo").mkdir(exist_ok=True)
(base / "demo/config.yaml").write_text(conf, encoding="utf8")
(base / "ready").write_text("ready", encoding="ascii")
stop = threading.Timer(850, server.shutdown)
stop.daemon = True
stop.start()
server.serve_forever()
server.server_close()
