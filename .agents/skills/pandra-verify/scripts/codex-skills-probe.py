"""Asks the running Codex which skills it finds, as it finds them.

Takes the oldest process whose command line holds `app-server`, starts that command line again
with that process's environment, so the new Codex has the same `skills.config` and home, and asks
it `skills/list` for the directory this file is in. Writes the answer's line to `skills.json`
beside this file, and gives up after 60 seconds. Linux only: it reads `/proc`.
"""

import json
import os
import select
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
DEADLINE = 60


def oldest_app_server():
    found = []
    for pid in os.listdir("/proc"):
        if not pid.isdigit() or int(pid) == os.getpid():
            continue
        try:
            with open(f"/proc/{pid}/cmdline", "rb") as f:
                argv = f.read().split(b"\0")[:-1]
            with open(f"/proc/{pid}/stat", "rb") as f:
                # The start time, field 22, counted after the name in parentheses.
                start = int(f.read().rsplit(b")", 1)[1].split()[19])
            with open(f"/proc/{pid}/environ", "rb") as f:
                env = f.read().split(b"\0")[:-1]
        except OSError:
            continue
        if b"app-server" in argv:
            found.append((start, argv, env))
    if not found:
        sys.exit("no app-server process")
    _, argv, env = min(found)
    return argv, dict(entry.split(b"=", 1) for entry in env if b"=" in entry)


def main():
    argv, env = oldest_app_server()
    codex = subprocess.Popen(
        argv, env=env, cwd=HERE, stdin=subprocess.PIPE, stdout=subprocess.PIPE
    )
    messages = [
        {"id": 1, "method": "initialize", "params": {"clientInfo": {"name": "verify", "version": "0"}}},
        {"method": "initialized"},
        {"id": 2, "method": "skills/list", "params": {"cwds": [HERE], "forceReload": True}},
    ]
    for message in messages:
        codex.stdin.write(json.dumps(message).encode() + b"\n")
    codex.stdin.flush()
    end = time.monotonic() + DEADLINE
    pending = b""
    try:
        while time.monotonic() < end:
            ready, _, _ = select.select([codex.stdout], [], [], end - time.monotonic())
            if not ready:
                break
            chunk = os.read(codex.stdout.fileno(), 65536)
            if not chunk:
                break
            pending += chunk
            *lines, pending = pending.split(b"\n")
            for line in lines:
                try:
                    answer = json.loads(line)
                except ValueError:
                    continue
                if answer.get("id") == 2:
                    with open(os.path.join(HERE, "skills.json"), "wb") as f:
                        f.write(line + b"\n")
                    return
        sys.exit("no answer to skills/list")
    finally:
        codex.kill()
        codex.wait()


main()
