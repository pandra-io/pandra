#!/usr/bin/env python3
"""A stand-in for OpenAI's Responses API, for recording Codex app-server transcripts.

Usage: mock_api.py <script.json> <port-file> <log>

Listens on 127.0.0.1 at a free port, which it writes to <port-file>. Every request is appended to
<log> as one JSON line (method, path with its query, header names, the Authorization header's
value, and the body). `POST .../responses` is answered with the next entry of <script.json>, a JSON
list whose entries are either {"events": [...]} (sent as a server-sent event stream, each event as
`event: <its type>` and `data: <the event>`) or {"status": <code>, "body": {...}}, and may carry
"match" (a text the request's body must contain), "unless" (a text it must not contain), and
"agent" (the agent the request is made for, such as `/root` or a sub-agent's `/root/worker`). A
request takes the first unused entry that fits it, or repeats the last one that fits, so parallel
requests, such as a sub-agent's beside its parent's, get their own answers. A WebSocket upgrade is answered 426, which sends Codex to HTTPS at
once; any other request is answered 404.

Standard library only; never run by cargo test.
"""

import http.server
import json
import os
import sys
import threading


def main():
    script_path, port_file, log_path = sys.argv[1:4]
    with open(script_path, encoding="utf-8") as f:
        script = json.load(f)
    lock = threading.Lock()
    used = [False] * len(script)

    def agent_of(body):
        try:
            metadata = body["client_metadata"]["x-codex-turn-metadata"]
            return json.loads(metadata)["agent_name"]
        except (KeyError, TypeError, ValueError):
            return None

    def fits(entry, text, agent):
        return (
            entry.get("match", "") in text
            and not ("unless" in entry and entry["unless"] in text)
            and entry.get("agent", agent) == agent
        )

    def take(body):
        text = json.dumps(body)
        agent = agent_of(body)
        with lock:
            fitting = [i for i, entry in enumerate(script) if fits(entry, text, agent)]
            fresh = [i for i in fitting if not used[i]]
            if not fitting:
                return {"status": 500, "body": {"error": {"message": "no scripted answer"}}}
            index = fresh[0] if fresh else fitting[-1]
            used[index] = True
            return script[index]

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *args):
            pass

        def record(self, body):
            entry = {
                "method": self.command,
                "path": self.path,
                "headers": sorted(self.headers.keys()),
                "authorization": self.headers.get("Authorization"),
                "body": body,
            }
            with lock, open(log_path, "a", encoding="utf-8") as log:
                log.write(json.dumps(entry) + "\n")

        def read_body(self):
            length = int(self.headers.get("Content-Length") or 0)
            raw = self.rfile.read(length) if length else b""
            try:
                return json.loads(raw) if raw else None
            except ValueError:
                return raw.decode("utf-8", "replace")

        def answer(self, status, content_type, payload):
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        def not_found(self):
            self.record(self.read_body())
            self.answer(404, "application/json", b'{"error":{"message":"not found"}}')

        def do_GET(self):
            # A WebSocket upgrade is refused with 426, on which Codex goes to HTTPS at once
            # instead of retrying the socket.
            if self.headers.get("Upgrade", "").lower() == "websocket":
                self.record(None)
                self.answer(426, "application/json", b'{"error":{"message":"use https"}}')
                return
            self.not_found()

        do_PUT = not_found
        do_DELETE = not_found

        def do_POST(self):
            body = self.read_body()
            self.record(body)
            if not self.path.split("?")[0].endswith("/responses"):
                self.answer(404, "application/json", b'{"error":{"message":"not found"}}')
                return
            entry = take(body)
            if "events" in entry:
                out = []
                for event in entry["events"]:
                    out.append(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n")
                self.answer(200, "text/event-stream", "".join(out).encode("utf-8"))
            else:
                payload = json.dumps(entry.get("body", {})).encode("utf-8")
                self.answer(entry["status"], "application/json", payload)

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    with open(port_file + ".tmp", "w", encoding="utf-8") as f:
        f.write(str(server.server_address[1]))
    os.replace(port_file + ".tmp", port_file)
    server.serve_forever()


if __name__ == "__main__":
    main()
