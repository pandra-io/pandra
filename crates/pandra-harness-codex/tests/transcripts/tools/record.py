#!/usr/bin/env python3
"""Records one Codex app-server transcript against the stand-in for the model API.

Usage: record.py <codex> <case.json> <out.jsonl> [<rollout.jsonl>]

The case is a JSON object:

- "setup": {"login": true to run `codex login --with-api-key` with a fake key first,
  "git": true to make the workspace a Git repository, "home": {path: text} and
  "workspace": {path: text} files to write first}.
- "script": the entries mock_api.py answers `POST /v1/responses` with.
- "env": variables for the app server beside PATH, HOME, and CODEX_HOME.
- "config": `-c` overrides; `<mock>` stands for the stand-in's base URL,
  `http://127.0.0.1:<port>/v1`.
- "runs": a list of app-server processes started one after the other in the same home and
  workspace, each {"config": more overrides, "record": false to leave it out of the transcript,
  "client": [steps]}. A step is {"send": <a JSON value or a raw line, or absent to only wait>, "wait": <what to wait for
  before the next step>, "capture": {"<name>": "<dotted path in the waited message>"}}; "wait" is
  {"id": <a response's id>} or {"method": "<a notification or request method>"}, optionally with
  "match": {"<dotted path>": <value>}, a list of those to wait for all of them in any order, or
  null to go on at once. In a sent line, `"${name}"` is replaced by the value captured in this
  or an earlier run as JSON and `${name}` inside a string by its text; `<home>`, `<workspace>`,
  `<mock>`, and `<tools>` (this directory) are replaced in sent lines, files, and overrides.

Every line of both directions of a recorded run is written in order to <out.jsonl> as
{"dir": "in" | "out", "line": "<the line's text>"}, `in` being what the client wrote, with
`"emittedAtMs":<n>` removed, the installation ID replaced by a fixed test UUID, and the home's
and workspace's paths replaced by `<home>` and `<workspace>`.

With <rollout.jsonl>, the one rollout the runs left under the home's `sessions/` is written there
too, with the same paths replaced, and, in every line the record reader shows nothing for (any
line but a `response_item` tool call, its output, or a web search call, and an `event_msg`
`item_completed`), every string longer than 200 characters replaced by `[reduced]`, which leaves
out Codex's instructions and tool descriptions; those lines are written again compactly.

The scratch directories are made under $CODEX_RECORD_DIR (default ~/.cache/pandra-codex-record),
outside TMPDIR, since Codex refuses helper binaries under it. Standard library only; never run by
cargo test.
"""

import json
import os
import queue
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

TOOLS = os.path.dirname(os.path.abspath(__file__))
# Codex's sandbox makes these empty mount targets in the system's temporary directory when it runs
# a command; a `.git` there makes every directory below look like part of a repository.
SANDBOX_LEFTOVERS = [".git", ".codex", ".agents", ".aws"]
WAIT_SECONDS = 60
EXIT_SECONDS = 10


def dotted(value, path):
    for part in path.split("."):
        if isinstance(value, list):
            value = value[int(part)]
        elif isinstance(value, dict):
            value = value.get(part)
        else:
            return None
    return value


def substitute(text, captured, places):
    for name, value in captured.items():
        text = text.replace(f'"${{{name}}}"', json.dumps(value))
        text = text.replace(f"${{{name}}}", value if isinstance(value, str) else json.dumps(value))
    for name, value in places.items():
        text = text.replace(name, value)
    return text


INSTALLATION_ID = "00000000-0000-4000-8000-000000000000"


def reduce(text, places):
    text = re.sub(r',"emittedAtMs":\d+', "", text)
    text = re.sub(r'"emittedAtMs":\d+,?', "", text)
    # The scratch home's installation ID changes on every recording and identifies nothing a test needs.
    text = re.sub(r'"installationId":"[0-9a-f-]{36}"', f'"installationId":"{INSTALLATION_ID}"', text)
    for name, value in places.items():
        if name != "<mock>":
            text = text.replace(value, name)
    return text


# The `response_item` payloads the record reader reads; with `event_msg` `item_completed`, the
# lines a rollout keeps whole.
READ_PAYLOADS = {
    "function_call", "custom_tool_call", "local_shell_call", "function_call_output",
    "custom_tool_call_output", "web_search_call",
}


def shortened(value):
    if isinstance(value, str):
        return "[reduced]" if len(value) > 200 else value
    if isinstance(value, list):
        return [shortened(item) for item in value]
    if isinstance(value, dict):
        return {key: shortened(item) for key, item in value.items()}
    return value


def rollout_line(text, places):
    line = json.loads(text)
    payload = line.get("payload") or {}
    read = (line.get("type") == "event_msg" and payload.get("type") == "item_completed") or (
        line.get("type") == "response_item" and payload.get("type") in READ_PAYLOADS)
    if not read:
        text = json.dumps(shortened(line), ensure_ascii=False, separators=(",", ":"))
    return reduce(text, places)


def write_rollout(home, places, path):
    rollouts = sorted(
        os.path.join(root, name)
        for root, _, names in os.walk(os.path.join(home, "sessions"))
        for name in names
        if name.startswith("rollout-") and name.endswith(".jsonl")
    )
    if len(rollouts) != 1:
        sys.exit(f"expected one rollout, found {rollouts}")
    with open(rollouts[0], encoding="utf-8") as f, open(path, "w", encoding="utf-8") as out:
        for text in f:
            out.write(rollout_line(text.rstrip("\n"), places) + "\n")


def matches(message, wait):
    if "id" in wait:
        if message.get("id") != wait["id"] or "method" in message:
            return False
    elif message.get("method") != wait.get("method"):
        return False
    return all(dotted(message, path) == value for path, value in wait.get("match", {}).items())


def run_one(codex, case, run, places, env, workspace, transcript, captured):
    config = case.get("config", []) + run.get("config", [])
    args = [codex, "app-server"]
    for override in config:
        args += ["-c", substitute(override, {}, places)]
    proc = subprocess.Popen(
        args,
        cwd=workspace,
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=open(os.path.join(os.path.dirname(workspace), "stderr.log"), "ab"),
    )
    lines = []
    lock = threading.Lock()
    inbox = queue.Queue()

    def reader():
        for raw in proc.stdout:
            text = raw.decode("utf-8").rstrip("\n")
            with lock:
                lines.append(("out", text))
            inbox.put(text)
        inbox.put(None)

    thread = threading.Thread(target=reader, daemon=True)
    thread.start()
    for step in run["client"]:
        send = step.get("send")
        if send is not None:
            text = send if isinstance(send, str) else json.dumps(send, separators=(",", ":"))
            text = substitute(text, captured, places)
            with lock:
                lines.append(("in", text))
            proc.stdin.write(text.encode("utf-8") + b"\n")
            proc.stdin.flush()
        wait = step.get("wait")
        if not wait:
            continue
        pending = list(wait) if isinstance(wait, list) else [wait]
        deadline = time.monotonic() + WAIT_SECONDS
        while pending:
            remaining = deadline - time.monotonic()
            try:
                text = inbox.get(timeout=max(remaining, 0.01))
            except queue.Empty:
                text = None
                remaining = 0
            if text is None:
                if remaining <= 0 or not thread.is_alive():
                    sys.exit(f"gave up waiting for {wait}")
                continue
            try:
                message = json.loads(text)
            except ValueError:
                continue
            matched = [w for w in pending if matches(message, w)]
            if matched:
                pending.remove(matched[0])
                for name, path in step.get("capture", {}).items():
                    value = dotted(message, path)
                    if value is not None:
                        captured[name] = value
    proc.stdin.close()
    try:
        proc.wait(timeout=EXIT_SECONDS)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()
    thread.join(timeout=EXIT_SECONDS)
    if run.get("record", True):
        with lock:
            transcript.extend((direction, reduce(text, places)) for direction, text in lines)


def main():
    codex, case_path, out_path = sys.argv[1:4]
    rollout_path = sys.argv[4] if len(sys.argv) > 4 else None
    existing = {os.path.join("/tmp", name) for name in SANDBOX_LEFTOVERS
                if os.path.lexists(os.path.join("/tmp", name))}
    with open(case_path, encoding="utf-8") as f:
        case = json.load(f)
    base = os.environ.get("CODEX_RECORD_DIR", os.path.expanduser("~/.cache/pandra-codex-record"))
    os.makedirs(base, exist_ok=True)
    scratch = tempfile.mkdtemp(prefix="rec-", dir=base)
    home = os.path.join(scratch, "codex-home")
    user_home = os.path.join(scratch, "user-home")
    workspace = os.path.join(scratch, "workspace")
    for directory in (home, user_home, workspace):
        os.makedirs(directory)
    home, workspace = os.path.realpath(home), os.path.realpath(workspace)

    with open(os.path.join(scratch, "script.json"), "w", encoding="utf-8") as f:
        json.dump(case.get("script", [{"status": 500, "body": {}}]), f)
    port_file = os.path.join(scratch, "port")
    log = os.path.join(scratch, "requests.jsonl")
    mock = subprocess.Popen(
        [sys.executable, "-I", os.path.join(TOOLS, "mock_api.py"),
         os.path.join(scratch, "script.json"), port_file, log]
    )
    try:
        for _ in range(100):
            if os.path.exists(port_file):
                break
            time.sleep(0.05)
        with open(port_file, encoding="utf-8") as f:
            port = f.read().strip()
        places = {
            "<home>": home,
            "<workspace>": workspace,
            "<mock>": f"http://127.0.0.1:{port}/v1",
            "<tools>": TOOLS,
        }
        env = {"PATH": os.environ["PATH"], "HOME": user_home, "CODEX_HOME": home}
        env.update(case.get("env", {}))

        setup = case.get("setup", {})
        for root, files in ((home, setup.get("home", {})), (workspace, setup.get("workspace", {}))):
            for path, text in files.items():
                target = os.path.join(root, path)
                os.makedirs(os.path.dirname(target), exist_ok=True)
                with open(target, "w", encoding="utf-8") as f:
                    f.write(substitute(text, {}, places))
        if setup.get("git"):
            subprocess.run(["git", "init", "-q", workspace], check=True, env=env)
        if setup.get("login"):
            subprocess.run(
                [codex, "login", "--with-api-key"],
                input=b"sk-pandra-fake-key\n",
                env=env,
                check=True,
                stdout=subprocess.DEVNULL,
            )

        transcript = []
        captured = {}
        for run in case["runs"]:
            run_one(codex, case, run, places, env, workspace, transcript, captured)
        with open(out_path, "w", encoding="utf-8") as f:
            for direction, text in transcript:
                f.write(json.dumps({"dir": direction, "line": text}) + "\n")
        if rollout_path:
            write_rollout(home, places, rollout_path)
        print(f"recorded {len(transcript)} lines; scratch {scratch}")
    finally:
        mock.terminate()
        mock.wait()
    for name in SANDBOX_LEFTOVERS:
        path = os.path.join("/tmp", name)
        if path not in existing:
            try:
                os.rmdir(path)
            except OSError:
                pass
    if os.environ.get("CODEX_RECORD_KEEP") != "1":
        shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    main()
