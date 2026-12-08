// The tests of `pandra-hooks.js`, run with `node --test`: each loads the extension with a stub of
// Pi's `pi` object, a hooks file of shell hooks in a temporary directory, and a `ctx` that records
// the notices, then calls the handlers the extension registered.

"use strict";

const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { after, test } = require("node:test");

const ASSET = path.join(__dirname, "pandra-hooks.js");

// The directories the tests made, removed at the end.
const made = [];
after(() => {
  for (const dir of made) {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// A new directory, removed at the end.
function tempDir() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "pandra-hooks-"));
  made.push(dir);
  return dir;
}

// The extension, loaded once, so the process gets its handlers of exit and signals once.
const extension = require(ASSET);

// Starts the extension with `hooks`, each `{ event, matcher?, command, timeout? }`, the rest of
// the hooks file from `extra`, and Pi's tool list `tools`, in a new directory, and gives the
// handlers, the notices, the messages it sent, and the directory. The variable that names the file
// is set only while the extension reads it.
function load(hooks, permissionMode = "bypassPermissions", extra = {}, tools = []) {
  const dir = tempDir();
  const file = path.join(dir, "hooks.json");
  const listed = hooks.map((hook) => ({ matcher: null, timeout: 600, ...hook }));
  fs.writeFileSync(file, JSON.stringify({ permission_mode: permissionMode, resumed: false, ...extra, hooks: listed }));
  const handlers = {};
  const sent = [];
  const pi = {
    on: (event, handler) => {
      handlers[event] = handler;
    },
    sendMessage: (message, options) => sent.push({ message, options }),
    getAllTools: () => tools,
  };
  const previous = process.env.PANDRA_PI_HOOKS;
  process.env.PANDRA_PI_HOOKS = file;
  try {
    extension(pi);
  } finally {
    if (previous === undefined) {
      delete process.env.PANDRA_PI_HOOKS;
    } else {
      process.env.PANDRA_PI_HOOKS = previous;
    }
  }
  const notices = [];
  const ctx = {
    cwd: dir,
    ui: { notify: (text, type) => notices.push({ text, type }) },
    sessionManager: {
      getSessionId: () => "s-1",
      getSessionFile: () => "/sessions/s-1.jsonl",
    },
  };
  const call = (event, payload) => handlers[event](payload, ctx);
  return { call, notices, sent, dir };
}

// A command that writes its input to `name` in its working directory, then runs `then`.
function saving(name, then) {
  return `cat > ${name}; ${then}`;
}

function read(dir, name) {
  return JSON.parse(fs.readFileSync(path.join(dir, name), "utf8"));
}

// Waits on the event loop, without timers, until `check` holds, for at most 10 seconds.
async function until(check, what) {
  const deadline = Date.now() + 10000;
  while (!check()) {
    assert.ok(Date.now() < deadline, `${what} in time`);
    await new Promise((resolve) => setImmediate(resolve));
  }
}

// Whether process `pid` is gone: no such process, or a zombie no one reaped yet.
function gone(pid) {
  try {
    process.kill(pid, 0);
  } catch (error) {
    return error.code === "ESRCH";
  }
  try {
    const stat = fs.readFileSync(`/proc/${pid}/stat`, "utf8");
    return stat.slice(stat.lastIndexOf(")") + 2).startsWith("Z");
  } catch (_error) {
    return false;
  }
}

// The entry of Pi's tool list for the tool `name` of the MCP server `server`, as Pi 1.5.2 gives it.
function mcpTool(server, name) {
  return { name, namespace: { name: `mcp__${server.replace(/-/g, "_")}`, aliases: [server] } };
}

// A server name of 50 characters, whose prefix Pi cuts, and Pi's name for its tool `search`.
const LONG = `long-${"x".repeat(45)}`;
const LONG_TOOL = `mcp__long_${"x".repeat(45)}_1a2b3c4d`;

function bash(command) {
  return { toolName: "bash", toolCallId: "call-1", input: { command } };
}

test("a PreToolUse hook that exits 2 blocks with its reason and reads the event", async () => {
  const { call, dir } = load([
    { event: "PreToolUse", matcher: "Bash", command: saving("in.json", "echo 'no force pushes' >&2; exit 2") },
  ]);

  const result = await call("tool_call", bash("git push -f"));

  assert.deepEqual(result, { block: true, reason: "no force pushes" });
  assert.deepEqual(read(dir, "in.json"), {
    session_id: "s-1",
    transcript_path: "/sessions/s-1.jsonl",
    cwd: dir,
    hook_event_name: "PreToolUse",
    permission_mode: "bypassPermissions",
    tool_name: "Bash",
    tool_input: { command: "git push -f" },
    tool_use_id: "call-1",
  });
});

test("the permission mode is the file's", async () => {
  const { call, dir } = load([{ event: "PreToolUse", command: saving("in.json", "exit 0") }], "default");

  await call("tool_call", bash("ls"));

  assert.equal(read(dir, "in.json").permission_mode, "default");
});

test("an allow with updatedInput gives the tool the new input", async () => {
  const output = JSON.stringify({
    hookSpecificOutput: { permissionDecision: "allow", updatedInput: { command: "cargo test --locked" } },
  });
  const { call } = load([{ event: "PreToolUse", command: `echo '${output}'` }]);
  const event = bash("cargo test");

  const result = await call("tool_call", event);

  assert.equal(result, undefined);
  assert.deepEqual(event.input, { command: "cargo test --locked" });
});

test("a matcher selects tools by Claude Code's names and by regular expression", async () => {
  const rows = [
    { name: "list, Pi's edit", matcher: "Edit|Write", tool: "edit", runs: true },
    { name: "list, Pi's read", matcher: "Edit|Write", tool: "read", runs: false },
    { name: "regular expression", matcher: "^mcp__", tool: "mcp__s__t", runs: true },
    { name: "regular expression on Claude Code's name", matcher: "^Gl", tool: "find", runs: true },
  ];
  for (const row of rows) {
    const { call, dir } = load([{ event: "PreToolUse", matcher: row.matcher, command: "touch ran" }]);

    await call("tool_call", { toolName: row.tool, toolCallId: "c", input: {} });

    assert.equal(fs.existsSync(path.join(dir, "ran")), row.runs, row.name);
  }
});

test("a matcher selects a tool of the run's MCP servers by its server's declared name", async () => {
  const rows = [
    { name: "a server Pi renamed", matcher: "mcp__my-server__.*", tool: "mcp__my_server__delete_repo", runs: true },
    { name: "another server", matcher: "mcp__my-server__.*", tool: "mcp__docs__search", runs: false },
    { name: "a server named as Pi names it", matcher: "mcp__my_server__.*", tool: "mcp__my_server__x", runs: true },
    { name: "a list of the declared name", matcher: "mcp__docs__search", tool: "mcp__docs__search", runs: true },
    { name: "a list of Pi's name", matcher: "mcp__my_server__x", tool: "mcp__my_server__x", runs: false },
    { name: "a tool's result", event: "PostToolUse", matcher: "mcp__my-server__.*", tool: "mcp__my_server__x", runs: true },
    { name: "a server whose name extends another's", matcher: "mcp__a__b-c__.*", tool: "mcp__a__b_c__search", runs: true },
    { name: "a name Pi cut inside the server's", matcher: `mcp__${LONG}__.*`, tool: LONG_TOOL, runs: true },
    { name: "a tool Pi gives no server", matcher: "mcp__my-server__.*", tool: "mcp__my_server__y", runs: false },
    { name: "another extension's tool with a namespace", matcher: "deploy", tool: "deploy", runs: true },
  ];
  const tools = [
    mcpTool("my-server", "mcp__my_server__delete_repo"),
    mcpTool("my-server", "mcp__my_server__x"),
    mcpTool("docs", "mcp__docs__search"),
    mcpTool("a", "mcp__a__list"),
    mcpTool("a__b-c", "mcp__a__b_c__search"),
    mcpTool(LONG, LONG_TOOL),
    { name: "mcp__my_server__y" },
    { name: "deploy", namespace: { name: "deployment", aliases: ["ops"] } },
  ];
  for (const row of rows) {
    const event = row.event ?? "PreToolUse";
    const { call, dir } = load([{ event, matcher: row.matcher, command: "touch ran" }], "default", {}, tools);

    const payload = { toolName: row.tool, toolCallId: "c", input: {}, content: [], isError: false };
    await call(event === "PreToolUse" ? "tool_call" : "tool_result", payload);

    assert.equal(fs.existsSync(path.join(dir, "ran")), row.runs, row.name);
  }
});

test("an MCP tool whose name Pi may have rewritten is shown once to a matcher that misses it", async () => {
  const rows = [
    {
      name: "a declared name Pi rewrote",
      matcher: "mcp__my-server__delete-repo",
      tool: "mcp__my_server__delete_repo",
      notices: 1,
      said: /mcp__my_server__delete_repo .*my-server.*declared name/,
    },
    { name: "a matcher that selects it", matcher: "mcp__my-server__delete.repo", tool: "mcp__my_server__delete_repo", notices: 0 },
    { name: "a name Pi kept", matcher: "mcp__my-server__x", tool: "mcp__my_server__search", notices: 0 },
    { name: "a matcher of no MCP tool", matcher: "Bash", tool: "mcp__my_server__delete_repo", notices: 0 },
    { name: "a matcher of another server", matcher: "mcp__docs__a-b", tool: "mcp__my_server__delete_repo", notices: 0 },
    {
      name: "a matcher with Pi's server prefix",
      matcher: "mcp__my_server__delete-repo",
      tool: "mcp__my_server__delete_repo",
      notices: 1,
      said: /mcp__my_server__delete_repo .*my-server.*declared name/,
    },
    { name: "a tool of no server of the run", matcher: "mcp__my-server__x", tool: "mcp__other__a_b", notices: 0 },
    { name: "a hook of another event", event: "PostToolUse", matcher: "mcp__my-server__x", tool: "mcp__my_server__a_b", notices: 0 },
    {
      name: "two tools",
      matcher: "mcp__my-server__x",
      tool: "mcp__my_server__delete_repo",
      other: "mcp__my_server__a_b",
      notices: 2,
      said: /mcp__my_server__delete_repo .*my-server.*declared name/,
    },
    {
      name: "a name Pi cut inside the server's",
      matcher: `mcp__${LONG}__search`,
      tool: LONG_TOOL,
      notices: 1,
      said: /mcp__long_x{45}_1a2b3c4d .*long-x{45}.*declared name/,
    },
  ];
  const tools = [
    mcpTool("my-server", "mcp__my_server__delete_repo"),
    mcpTool("my-server", "mcp__my_server__search"),
    mcpTool("my-server", "mcp__my_server__a_b"),
    mcpTool(LONG, LONG_TOOL),
    { name: "mcp__other__a_b" },
  ];
  for (const row of rows) {
    const { call, notices, dir } = load(
      [{ event: row.event ?? "PreToolUse", matcher: row.matcher, command: "touch ran" }],
      "default",
      {},
      tools,
    );

    await call("tool_call", { toolName: row.tool, toolCallId: "c", input: {} });
    await call("tool_call", { toolName: row.tool, toolCallId: "d", input: {} });
    await call("tool_call", { toolName: row.other ?? row.tool, toolCallId: "e", input: {} });

    assert.equal(notices.length, row.notices, row.name);
    if (row.notices > 0) {
      assert.equal(notices[0].type, "warning");
      assert.match(notices[0].text, row.said, row.name);
      assert.equal(fs.existsSync(path.join(dir, "ran")), false);
    }
  }
});

test("the input names an MCP tool as Pi names it", async () => {
  const { call, dir } = load(
    [{ event: "PreToolUse", matcher: "mcp__my-server__.*", command: saving("in.json", "exit 0") }],
    "default",
    {},
    [mcpTool("my-server", "mcp__my_server__delete_repo")],
  );

  await call("tool_call", { toolName: "mcp__my_server__delete_repo", toolCallId: "c", input: {} });

  assert.equal(read(dir, "in.json").tool_name, "mcp__my_server__delete_repo");
});

test("a matcher JavaScript cannot read matches nothing and is shown", async () => {
  const { call, notices, dir } = load([{ event: "PreToolUse", matcher: "(?i)x", command: "touch ran" }]);

  await call("tool_call", { toolName: "x", toolCallId: "c", input: {} });

  assert.equal(fs.existsSync(path.join(dir, "ran")), false);
  assert.equal(notices.length, 1);
  assert.equal(notices[0].type, "warning");
  assert.match(notices[0].text, /\(\?i\)x|matcher/);
});

test("PostToolUse context and a block are added to the tool's result", async () => {
  const block = JSON.stringify({ decision: "block", reason: "the tests failed" });
  const { call, dir } = load([
    { event: "PostToolUse", command: saving("in.json", "echo 'ran in 3s'") },
    { event: "PostToolUse", command: `echo '${block}'` },
  ]);
  const content = [{ type: "text", text: "ok" }];

  const result = await call("tool_result", { ...bash("make"), content, isError: false });

  assert.deepEqual(result, {
    content: [
      { type: "text", text: "ok" },
      { type: "text", text: "ran in 3s\nthe tests failed" },
    ],
  });
  assert.deepEqual(read(dir, "in.json").tool_response, { content, isError: false });
});

test("SessionStart context reaches the next turn", async () => {
  const context = JSON.stringify({ hookSpecificOutput: { additionalContext: "use pnpm" } });
  const { call, sent, dir } = load([
    { event: "SessionStart", matcher: "clear", command: saving("in.json", `echo '${context}'`) },
  ]);

  await call("session_start", { reason: "new" });

  assert.deepEqual(sent, [
    {
      message: { customType: "pandra-hook", content: "use pnpm", display: false },
      options: { deliverAs: "nextTurn" },
    },
  ]);
  assert.equal(read(dir, "in.json").source, "clear");
});

test("a UserPromptSubmit block drops the prompt and shows the reason", async () => {
  const { call, notices } = load([{ event: "UserPromptSubmit", command: "echo 'no secrets' >&2; exit 2" }]);

  const result = await call("input", { text: "print the key", source: "rpc" });

  assert.deepEqual(result, { action: "handled" });
  assert.deepEqual(notices, [{ text: "The UserPromptSubmit hook blocked the prompt: no secrets", type: "warning" }]);
});

test("a UserPromptSubmit hook runs once per prompt and its context goes with it", async () => {
  const { call, dir } = load([
    { event: "UserPromptSubmit", command: saving("in.json", "echo x >> count; echo 'be brief'") },
  ]);

  const input = await call("input", { text: "hello", source: "rpc" });
  const start = await call("before_agent_start", { messageType: "user", prompt: "hello" });

  assert.deepEqual(input, { action: "continue" });
  assert.deepEqual(start, { message: { customType: "pandra-hook", content: "be brief", display: false } });
  assert.equal(fs.readFileSync(path.join(dir, "count"), "utf8"), "x\n");
  assert.equal(read(dir, "in.json").prompt, "hello");
});

test("a Stop block keeps the turn going with its reason", async () => {
  const { call, dir } = load([
    { event: "Stop", command: saving("in.json", "echo 'run the tests first' >&2; exit 2") },
  ]);

  const first = await call("agent_before_settle", { outcome: "completed" });
  const active = read(dir, "in.json").stop_hook_active;
  await call("agent_before_settle", { outcome: "completed" });

  assert.deepEqual(first, {
    entries: [
      { type: "custom_message", customType: "pandra-hook", content: "run the tests first", display: true },
    ],
    continue: true,
  });
  assert.equal(active, false);
  assert.equal(read(dir, "in.json").stop_hook_active, true);
});

test("a hook that leaves a process holding its output settles when it exits", { timeout: 10000 }, async (t) => {
  const fifo = path.join(tempDir(), "fifo");
  execFileSync("mkfifo", [fifo]);
  // Ends the process that holds the hook's output, unless it is gone already.
  t.after(() => {
    try {
      fs.closeSync(fs.openSync(fifo, fs.constants.O_WRONLY | fs.constants.O_NONBLOCK));
    } catch (_error) {
      // No reader left.
    }
  });
  // A runner that waits for the output to close settles only at the timeout, as a failure.
  const { call } = load([
    { event: "PreToolUse", command: `cat '${fifo}' > /dev/null & echo 'held' >&2; exit 2`, timeout: 5 },
  ]);

  const result = await call("tool_call", bash("ls"));

  assert.deepEqual(result, { block: true, reason: "held" });
});

test("a hook past its timeout is stopped with what it started", { timeout: 10000 }, async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { call, notices, dir } = load([
    { event: "PreToolUse", command: "sleep 30 & echo $! > pid.tmp && mv pid.tmp pid; wait", timeout: 5 },
  ]);
  let settled = false;
  const pending = call("tool_call", bash("ls")).then((result) => {
    settled = true;
    return result;
  });
  const pidFile = path.join(dir, "pid");
  await until(() => fs.existsSync(pidFile), "the hook starts its child");
  const pid = Number(fs.readFileSync(pidFile, "utf8"));

  t.mock.timers.tick(4999);
  for (let i = 0; i < 20; i += 1) {
    await new Promise((resolve) => setImmediate(resolve));
  }
  assert.equal(settled, false, "nothing settles before the timeout");
  t.mock.timers.tick(1);
  const result = await pending;

  assert.equal(result, undefined);
  assert.equal(notices.length, 1);
  assert.match(notices[0].text, /timeout/);
  await until(() => gone(pid), "the hook's child is gone");
});

test("a hook that writes more than 1 MiB across its two streams fails", async () => {
  const { call, notices } = load([
    {
      event: "PreToolUse",
      command: "head -c 614400 /dev/zero | tr '\\0' a; head -c 614400 /dev/zero | tr '\\0' b >&2; exit 2",
    },
  ]);

  const result = await call("tool_call", bash("ls"));

  assert.equal(result, undefined, "a failure blocks nothing");
  assert.equal(notices.length, 1);
  assert.match(notices[0].text, /1 MiB/);
});

test("a hook that writes 1 MiB less one byte succeeds", async () => {
  const { call, notices } = load([
    { event: "PostToolUse", command: "head -c 1048575 /dev/zero | tr '\\0' a" },
  ]);

  const result = await call("tool_result", { ...bash("ls"), content: [], isError: false });

  assert.deepEqual(notices, []);
  assert.equal(result.content[0].text.length, 1048575);
});

test("the hooks of one event write at most 4 MiB together", async () => {
  const hook = (letter) => ({
    event: "PostToolUse",
    command: `head -c 921600 /dev/zero | tr '\\0' ${letter}`,
  });
  const { call, notices } = load(["a", "b", "c", "d", "e"].map(hook));

  const result = await call("tool_result", { ...bash("ls"), content: [], isError: false });

  assert.equal(notices.length, 1);
  assert.match(notices[0].text, /4 MiB/);
  const text = result.content[0].text;
  assert.equal(text.length, 4 * 921600 + 3);
  assert.equal(text.at(-1), "d", "the first four hooks' results are kept");
});

test("Pi's shutdown stops the hooks still running", { timeout: 10000 }, async () => {
  const { call, dir } = load([
    { event: "PreToolUse", command: "sleep 30 & echo $! > pid.tmp && mv pid.tmp pid; wait" },
  ]);
  const pending = call("tool_call", bash("ls"));
  const pidFile = path.join(dir, "pid");
  await until(() => fs.existsSync(pidFile), "the hook starts its child");
  const pid = Number(fs.readFileSync(pidFile, "utf8"));

  await call("session_shutdown", { reason: "quit" });

  await until(() => gone(pid), "the hook's child is gone");
  await pending;
});

test("every one of many hooks running at once answers with what it wrote", async () => {
  const deny = JSON.stringify({
    hookSpecificOutput: { permissionDecision: "deny", permissionDecisionReason: "not now" },
  });
  // A hook that reads its input before it answers, as hooks do, exits right after its answer.
  const { call } = load([{ event: "PreToolUse", command: `cat > /dev/null; echo '${deny}'` }]);

  const results = [];
  for (let round = 0; round < 4; round += 1) {
    const calls = Array.from({ length: 25 }, () => call("tool_call", bash("ls")));
    results.push(...(await Promise.all(calls)));
  }

  const allowed = results.filter((result) => result === undefined).length;
  assert.equal(allowed, 0, `${allowed} of ${results.length} calls lost the hook's deny`);
});

test("a signal while a SessionStart hook runs stops it and starts no other hook", { timeout: 10000 }, async () => {
  const rows = [
    { name: "no handler of Pi's yet", piHandler: false, ended: { code: null, signal: "SIGTERM" } },
    { name: "a handler of Pi's", piHandler: true, ended: { code: 0, signal: null } },
  ];
  for (const row of rows) {
    const dir = tempDir();
    const file = path.join(dir, "hooks.json");
    const first = "sleep 30 & echo $! > pid.tmp && mv pid.tmp pid; wait";
    const hooks = [first, "touch second"].map((command) => ({ event: "SessionStart", matcher: null, command, timeout: 600 }));
    fs.writeFileSync(file, JSON.stringify({ permission_mode: "default", resumed: false, hooks }));
    // A Pi that runs the extension's SessionStart handler, with or without a signal handler of its
    // own that keeps it running, and ends once the handler settled.
    const pi = `
      ${row.piHandler ? 'process.on("SIGTERM", () => {});' : ""}
      const handlers = {};
      require(${JSON.stringify(ASSET)})({ on: (event, handler) => { handlers[event] = handler; }, sendMessage: () => {} });
      const ctx = { cwd: ${JSON.stringify(dir)}, ui: { notify: () => {} }, sessionManager: { getSessionId: () => "s", getSessionFile: () => null } };
      handlers.session_start({ reason: "startup" }, ctx).then(() => process.exit(0));
    `;
    const { spawn } = require("node:child_process");
    const child = spawn(process.execPath, ["-e", pi], { env: { ...process.env, PANDRA_PI_HOOKS: file }, stdio: "ignore" });
    const ended = new Promise((resolve) => child.on("exit", (code, signal) => resolve({ code, signal })));
    const pidFile = path.join(dir, "pid");
    await until(() => fs.existsSync(pidFile), `${row.name}: the hook starts its child`);
    const pid = Number(fs.readFileSync(pidFile, "utf8"));

    child.kill("SIGTERM");

    assert.deepEqual(await ended, row.ended, row.name);
    await until(() => gone(pid), `${row.name}: the hook's child is gone`);
    assert.equal(fs.existsSync(path.join(dir, "second")), false, `${row.name}: no hook starts after the signal`);
  }
});

test("a notice shows what would act on the terminal escaped", async () => {
  const { call, notices } = load([{ event: "UserPromptSubmit", command: "printf 'no\\033[2J\\nsecrets\\342\\200\\256' >&2; exit 2" }]);

  await call("input", { text: "print the key", source: "interactive" });

  assert.deepEqual(notices, [{ text: "The UserPromptSubmit hook blocked the prompt: no\\u{1b}[2J\nsecrets\\u{202e}", type: "warning" }]);
});

test("Pi's startup on a conversation Pandra resumed is a resume", async () => {
  const rows = [
    { name: "resumed", resumed: true, source: "resume" },
    { name: "new", resumed: false, source: "startup" },
  ];
  for (const row of rows) {
    const { call, dir } = load([{ event: "SessionStart", command: saving("in.json", "exit 0") }], "default", { resumed: row.resumed });

    await call("session_start", { reason: "startup" });

    assert.equal(read(dir, "in.json").source, row.source, row.name);
  }
});

test("the context of a prompt queued into a running turn goes with it", async () => {
  const { call, sent } = load([{ event: "UserPromptSubmit", command: "echo 'be brief'" }]);

  const input = await call("input", { text: "also this", source: "rpc", streamingBehavior: "steer" });
  const start = await call("before_agent_start", { messageType: "user", prompt: "next" });

  assert.deepEqual(input, { action: "transform", text: "also this\n\nbe brief" });
  assert.deepEqual(sent, [], "no entry of its own in the queue");
  assert.equal(start, undefined, "the next prompt does not take the queued prompt's context");
});
