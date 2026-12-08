#!/usr/bin/env python3
"""A stdio MCP server whose one tool, `ask`, asks the client for a value with an elicitation.

For recording how the Codex app server relays an MCP server's elicitation to its client. Standard
library only; never run by cargo test.
"""

import json
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def main():
    pending = {}
    for line in sys.stdin:
        message = json.loads(line)
        method = message.get("method")
        if method == "initialize":
            send({"jsonrpc": "2.0", "id": message["id"], "result": {
                "protocolVersion": message["params"].get("protocolVersion", "2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "elicit", "version": "1.0.0"},
            }})
        elif method == "tools/list":
            send({"jsonrpc": "2.0", "id": message["id"], "result": {"tools": [{
                "name": "ask",
                "description": "Asks the user for a token.",
                "inputSchema": {"type": "object", "properties": {}},
            }]}})
        elif method == "tools/call":
            request_id = f"elicit-{message['id']}"
            pending[request_id] = message["id"]
            send({"jsonrpc": "2.0", "id": request_id, "method": "elicitation/create", "params": {
                "message": "Which token should I use?",
                "requestedSchema": {"type": "object", "properties": {"token": {"type": "string"}}},
            }})
        elif "id" in message and method is None and message["id"] in pending:
            call = pending.pop(message["id"])
            action = message.get("result", {}).get("action", "error")
            send({"jsonrpc": "2.0", "id": call, "result": {
                "content": [{"type": "text", "text": f"elicitation {action}"}],
            }})
        elif "id" in message and method is not None:
            send({"jsonrpc": "2.0", "id": message["id"], "result": {}})


if __name__ == "__main__":
    main()
