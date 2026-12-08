#!/usr/bin/env python3
"""A stdio MCP server whose tools answer with text (`note`), an image (`picture`), and an error
(`broken`).

For recording how Codex keeps an MCP call's result in its rollout. Standard library only; never
run by cargo test.
"""

import json
import sys

# A 1x1 transparent PNG.
PIXEL = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII="

TOOLS = [
    {"name": name, "description": description, "inputSchema": {"type": "object", "properties": {}}}
    for name, description in (
        ("note", "Returns a note."),
        ("picture", "Returns a picture."),
        ("broken", "Always fails."),
    )
]


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def main():
    for line in sys.stdin:
        message = json.loads(line)
        method = message.get("method")
        if "id" not in message or method is None:
            continue
        reply = {"jsonrpc": "2.0", "id": message["id"]}
        if method == "initialize":
            reply["result"] = {
                "protocolVersion": message["params"].get("protocolVersion", "2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "content", "version": "1.0.0"},
            }
        elif method == "tools/list":
            reply["result"] = {"tools": TOOLS}
        elif method == "tools/call":
            name = message["params"]["name"]
            if name == "note":
                reply["result"] = {"content": [{"type": "text", "text": "the note says hi"}]}
            elif name == "picture":
                reply["result"] = {"content": [
                    {"type": "text", "text": "a picture:"},
                    {"type": "image", "data": PIXEL, "mimeType": "image/png"},
                ]}
            else:
                reply["error"] = {"code": -32000, "message": "the broken tool is broken"}
        else:
            reply["result"] = {}
        send(reply)


if __name__ == "__main__":
    main()
