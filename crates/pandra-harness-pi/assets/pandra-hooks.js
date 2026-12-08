// Pandra's extension for Pi that runs the agent's hooks, which every run of an agent with hooks
// loads with `-e`, in every interaction mode.
//
// It reads the hooks and the run's permission mode once, from the JSON file that
// `PANDRA_PI_HOOKS` names, and keeps no text of it as code. Each hook runs with `/bin/sh -c`, in a
// process group of its own, reads the event as JSON on its standard input, and answers as it
// answers Claude Code: exit 2 or a JSON decision blocks, `additionalContext` or plain text adds
// context, and anything else is a failure that blocks nothing and is shown as a warning.
//
// What Pi 1.5.2 gives, in `dist/core/extensions/types.d.ts` and the files it names:
// - `session_start` carries `reason` (`startup`, `reload`, `new`, `resume`, `fork`; :595), and
//   `pi.sendMessage(message, { deliverAs: "nextTurn" })` (:1303) queues a message that the next
//   run takes with its prompt (`_prepareRun` in `dist/core/agent-session.js:1541`).
// - `input` (:930) fires once per submitted prompt, before anything else, and `{ action:
//   "handled" }` (:942) drops it (`_runInputHandlers` in `agent-session.js:1658`);
//   `before_agent_start` fires once per run that a prompt starts (`agent-session.js:1552`), and
//   its result's `message` (:1145) goes to the agent with the prompt. The hooks of
//   `UserPromptSubmit` run in `input`, and the context they gave goes out in
//   `before_agent_start`, so they run once per prompt.
// - `tool_call`'s result (:1109) blocks with `{ block, reason }`, and its `event.input` is changed
//   in place to change the tool's arguments; `tool_result`'s event (:1005) carries `content` and
//   `isError`, and its result (:1134) replaces `content`.
// - `agent_before_settle` (:817) carries the run's `outcome`, and its result (:812) appends
//   session entries, such as a `custom_message`, and `continue: true` asks for one more turn.
// - `session_shutdown` (:657) fires when Pi quits, also on `SIGTERM` and `SIGHUP` in every mode
//   (`dist/modes/rpc/rpc-mode.js:283`, `dist/modes/print-mode.js:35`, and
//   `dist/modes/interactive/interactive-mode.js:3623`), but Pi installs those signal handlers only
//   after `session_start`'s handlers end, so a signal while a `SessionStart` hook runs ends Pi
//   without them; the extension's own handlers of the two signals stop the hooks first and, when
//   no handler of Pi's is there yet, end Pi as the signal would. `process.on("exit")` covers the
//   rest, but a Pi killed with `SIGKILL` runs none of them.
// - A Pi started with `--session` on a saved conversation reports `startup`, so the hooks file
//   says whether Pandra resumed the conversation, and that `startup` is given as `resume`.
// - `input` carries `streamingBehavior` (:937) when the prompt is queued into a running turn, which
//   runs no `before_agent_start` for it, and Pi's default queue gives each queued entry a request
//   of its own, so the context of its hooks is appended to the prompt's text with `{ action:
//   "transform" }` (:942), which keeps its images (`_runInputHandlers` in `agent-session.js:1654`).
// - Pi names a tool of an MCP server `mcp__<server>__<tool>` with each character other than
//   `[A-Za-z0-9_]` written as `_`, and a name over 64 characters, or one another tool of the run took,
//   cut to 55 and given `_` and 8 hex digits of a hash (`createMcpToolName` in `pi-mcp`'s
//   `dist/naming.js`). `pi.getAllTools()` (:1329) gives each such tool a `namespace` whose
//   `aliases` hold the server's declared name (`registerTools` in `dist/extensions/mcp/index.js`),
//   so the extension gives the server's name back; no event or tool field carries the tool's own.
// - `ctx.ui.notify` shows its text as it is, so a notice escapes what would act on the terminal.
// - Pi awaits a handler without a time limit (`dist/core/extensions/runner.js`), so the
//   extension stops a hook at its timeout itself.

"use strict";

const { spawn } = require("node:child_process");
const { readFileSync } = require("node:fs");

// The most a hook may write to its standard output and standard error together, and the most all
// the hooks of one event may write.
const MAX_HOOK_OUTPUT = 1024 * 1024;
const MAX_EVENT_OUTPUT = 4 * 1024 * 1024;

// The longest timer Node arms as it is asked, in milliseconds: a longer one fires at once.
const MAX_TIMER_MS = 2147483000;

// How long a hook that exited may still take to close its output, after which a process it left
// behind holding the output no longer keeps the event waiting.
const EXIT_GRACE_MS = 500;

// The type of the messages the extension gives the agent.
const MESSAGE_TYPE = "pandra-hook";

// Claude Code's name for each of Pi's tools that has one.
const CLAUDE_NAMES = {
  bash: "Bash",
  read: "Read",
  edit: "Edit",
  write: "Write",
  grep: "Grep",
  find: "Glob",
};

// A matcher made only of these characters is a list of exact names.
const LIST_MATCHER = /^[A-Za-z0-9_|]*$/;

// The value a `SessionStart` matcher matches for each of Pi's reasons; a reload runs no hook.
const SESSION_SOURCES = { startup: "startup", resume: "resume", fork: "fork", new: "clear" };

// The process groups of the hooks running, which Pi's shutdown kills.
const running = new Set();

function killGroup(pid) {
  try {
    process.kill(-pid, "SIGKILL");
  } catch (_error) {
    // The group is gone already.
  }
}

function killRunning() {
  for (const pid of running) {
    killGroup(pid);
  }
  running.clear();
}

process.on("exit", killRunning);

// Set once a signal ends Pi, after which no hook starts, also while a handler of Pi's runs on.
let stopping = false;

for (const signal of ["SIGTERM", "SIGHUP"]) {
  const onSignal = () => {
    stopping = true;
    killRunning();
    if (process.listenerCount(signal) === 1) {
      process.removeListener(signal, onSignal);
      process.kill(process.pid, signal);
    }
  };
  process.on(signal, onSignal);
}

// Characters that act on a terminal or vanish in it, other than the newline and the tab.
const HIDDEN = /[\p{Cc}\p{Cf}\p{Default_Ignorable_Code_Point}\u2028\u2029]/gu;

// `text` with each such character written as `\u{hex}`, as Pandra escapes untrusted text.
function shown(text) {
  return text.replace(HIDDEN, (c) => (c === "\n" || c === "\t" ? c : `\\u{${c.codePointAt(0).toString(16)}}`));
}

// Shows `text` as a warning, when the session can still show it.
function warn(ctx, text) {
  try {
    ctx.ui.notify(shown(text), "warning");
  } catch (_error) {
    // The failure stands without its notice.
  }
}

// Whether `matcher` selects `values`, the first of which is the name a list matches; `null` when
// JavaScript cannot read the matcher as a regular expression.
function matches(matcher, values) {
  if (values === null || matcher === undefined || matcher === null) {
    return true;
  }
  if (matcher === "" || matcher === "*") {
    return true;
  }
  if (LIST_MATCHER.test(matcher)) {
    return matcher.split("|").includes(values[0]);
  }
  let pattern;
  try {
    pattern = new RegExp(matcher);
  } catch (_error) {
    return null;
  }
  return values.some((value) => pattern.test(value));
}

// The names a matcher selects Pi's tool `piName` by, Claude Code's first. For a tool of an MCP
// server, whose name `pi`'s tool list gives in the tool's namespace, which Pi names `mcp__<server>`
// with `-` as `_` (`mcpNamespace`), also the server and the part of Pi's name after the server's,
// `null` when Pi cut the name inside the server's. Another extension's tool may have a namespace
// of its own, which names no server.
function toolNames(pi, piName) {
  const claude = CLAUDE_NAMES[piName];
  if (claude !== undefined) {
    return { values: [claude, piName] };
  }
  const namespace = pi.getAllTools().find((tool) => tool.name === piName)?.namespace;
  const server = namespace?.aliases?.[0];
  if (typeof server !== "string" || namespace.name !== `mcp__${server.replace(/-/g, "_")}`) {
    return { values: [piName, piName] };
  }
  const prefix = `mcp__${server.replace(/[^A-Za-z0-9_]/g, "_")}__`;
  const tool = piName.startsWith(prefix) ? piName.slice(prefix.length) : null;
  return { values: [`mcp__${server}__${tool ?? ""}`, piName], server, prefix, tool };
}

// Runs `hook` with `input`, charging what it writes to `budget`, and resolves to its exit and
// output, or to `{ failure }`.
function runHook(hook, input, budget) {
  return new Promise((resolve) => {
    let child;
    try {
      child = spawn("/bin/sh", ["-c", hook.command], {
        cwd: input.cwd,
        detached: true,
        stdio: ["pipe", "pipe", "pipe"],
      });
    } catch (error) {
      resolve({ failure: `it could not start: ${error.message}` });
      return;
    }
    const stdout = [];
    const stderr = [];
    let size = 0;
    let settled = false;
    const finish = (result) => {
      if (settled) {
        return;
      }
      settled = true;
      clearTimeout(timer);
      clearTimeout(grace);
      running.delete(child.pid);
      // Processes the hook started may hold its output open; the extension goes on without them.
      child.stdin.destroy();
      child.stdout.destroy();
      child.stderr.destroy();
      resolve(result);
    };
    const stop = (failure) => {
      if (child.pid !== undefined) {
        killGroup(child.pid);
      }
      finish({ failure });
    };
    let grace;
    const ms = Math.min(hook.timeout * 1000, MAX_TIMER_MS);
    const timer = setTimeout(() => stop(`it ran past its timeout of ${hook.timeout} seconds`), ms);
    if (child.pid !== undefined) {
      running.add(child.pid);
    }
    const take = (chunks) => (chunk) => {
      if (settled) {
        return;
      }
      if (size + chunk.length > MAX_HOOK_OUTPUT) {
        stop("it wrote more than 1 MiB");
        return;
      }
      if (budget.used + chunk.length > MAX_EVENT_OUTPUT) {
        stop("the event's hooks wrote more than 4 MiB");
        return;
      }
      size += chunk.length;
      budget.used += chunk.length;
      chunks.push(chunk);
    };
    child.stdout.on("data", take(stdout));
    child.stderr.on("data", take(stderr));
    const result = (code, signal) => ({
      code,
      signal,
      stdout: Buffer.concat(stdout).toString(),
      stderr: Buffer.concat(stderr).toString(),
    });
    child.on("error", (error) => finish({ failure: `it could not start: ${error.message}` }));
    child.on("close", (code, signal) => finish(result(code, signal)));
    // `close` comes once the output ended, which a process the hook left behind can delay forever.
    child.on("exit", (code, signal) => {
      if (!settled) {
        grace = setTimeout(() => finish(result(code, signal)), EXIT_GRACE_MS);
      }
    });
    child.stdin.on("error", () => {});
    child.stdin.end(JSON.stringify(input));
  });
}

// What a hook's `result` asks for: `{ block }`, `{ context, updatedInput }`, or `{ failure }`.
function answer(event, result) {
  if (result.failure !== undefined) {
    return result;
  }
  if (result.code === 2) {
    return { block: result.stderr.trim() || "a hook blocked it" };
  }
  if (result.code !== 0) {
    const status = result.code === null ? `it was killed by ${result.signal}` : `it exited with ${result.code}`;
    const said = result.stderr.trim();
    return { failure: said ? `${status}: ${said}` : status };
  }
  const text = result.stdout.trim();
  let json;
  if (text.startsWith("{")) {
    try {
      json = JSON.parse(text);
    } catch (_error) {
      json = undefined;
    }
  }
  if (json === undefined || json === null || typeof json !== "object" || Array.isArray(json)) {
    return { context: text || undefined };
  }
  const specific = json.hookSpecificOutput ?? {};
  if (event === "PreToolUse" && specific.permissionDecision === "deny") {
    return { block: specific.permissionDecisionReason || "a hook denied the tool" };
  }
  if (json.decision === "block") {
    return { block: json.reason || "a hook blocked it" };
  }
  const updatedInput = specific.permissionDecision === "allow" ? specific.updatedInput : undefined;
  return { context: specific.additionalContext, updatedInput };
}

// Runs the hooks of `event` that select `values` (`null` for an event without a matcher), one
// after another, until one blocks; resolves to the block, the contexts joined, and the last
// updated input.
async function runEvent(config, event, values, input, ctx) {
  const budget = { used: 0 };
  const contexts = [];
  let updatedInput;
  for (const hook of config.hooks) {
    if (stopping) {
      break;
    }
    if (hook.event !== event) {
      continue;
    }
    const selected = matches(hook.matcher, values);
    if (selected === null) {
      warn(ctx, `The ${event} hook ${hook.command} matches nothing: JavaScript cannot read its matcher`);
      continue;
    }
    if (!selected) {
      continue;
    }
    const full = { ...input, hook_event_name: event, permission_mode: config.permission_mode };
    const outcome = answer(event, await runHook(hook, full, budget));
    if (outcome.failure !== undefined) {
      warn(ctx, `The ${event} hook ${hook.command} failed: ${outcome.failure}`);
      continue;
    }
    if (outcome.block !== undefined) {
      return { block: outcome.block, context: contexts.join("\n") };
    }
    if (typeof outcome.context === "string" && outcome.context !== "") {
      contexts.push(outcome.context);
    }
    if (outcome.updatedInput !== undefined) {
      updatedInput = outcome.updatedInput;
    }
  }
  return { block: undefined, context: contexts.join("\n"), updatedInput };
}

// The fields every hook reads.
function common(ctx) {
  return {
    session_id: ctx.sessionManager.getSessionId(),
    transcript_path: ctx.sessionManager.getSessionFile() ?? null,
    cwd: ctx.cwd,
  };
}

function message(content, display) {
  return { customType: MESSAGE_TYPE, content, display };
}

module.exports = function (pi) {
  const file = process.env.PANDRA_PI_HOOKS;
  if (!file) {
    return;
  }
  const config = JSON.parse(readFileSync(file, "utf8"));
  // The context the hooks of the last prompt gave, for the run it starts.
  let promptContext = "";
  // Whether the turn went on because a `Stop` hook asked it to.
  let stopActive = false;
  // The MCP tools the notice below was shown for.
  const told = new Set();

  // The names a matcher selects Pi's tool `piName` by, after a notice, once for each tool, when Pi
  // may have written the tool's name otherwise than the server declares it (it has a `_`, or Pi cut
  // it) and a hook of `event` whose matcher names the tool's server, as declared or as Pi writes it,
  // does not select it.
  const namesOf = (event, piName, ctx) => {
    const names = toolNames(pi, piName);
    const kept = typeof names.tool === "string" && !names.tool.includes("_");
    if (names.server === undefined || kept || told.has(piName)) {
      return names.values;
    }
    const missed = config.hooks.some(
      (hook) =>
        hook.event === event &&
        typeof hook.matcher === "string" &&
        (hook.matcher.includes(`mcp__${names.server}__`) || hook.matcher.includes(names.prefix)) &&
        matches(hook.matcher, names.values) === false,
    );
    if (missed) {
      told.add(piName);
      warn(
        ctx,
        `Pi names the tool ${piName} of the MCP server ${names.server} with _ for each character other than letters, digits, and _, and shortens a long name, so a ${event} matcher written for the tool's declared name may not match it`,
      );
    }
    return names.values;
  };

  pi.on("session_start", async (event, ctx) => {
    const source = event.reason === "startup" && config.resumed ? "resume" : SESSION_SOURCES[event.reason];
    if (source === undefined) {
      return;
    }
    const input = { ...common(ctx), source };
    const outcome = await runEvent(config, "SessionStart", [source], input, ctx);
    if (outcome.context !== "") {
      pi.sendMessage(message(outcome.context, false), { deliverAs: "nextTurn" });
    }
  });

  pi.on("input", async (event, ctx) => {
    stopActive = false;
    const input = { ...common(ctx), prompt: event.text };
    const outcome = await runEvent(config, "UserPromptSubmit", null, input, ctx);
    if (outcome.block !== undefined) {
      promptContext = "";
      // Pandra's codec reads this start to tell the hook's reason from Pi's own warnings.
      warn(ctx, `The UserPromptSubmit hook blocked the prompt: ${outcome.block}`);
      return { action: "handled" };
    }
    if (event.streamingBehavior !== undefined) {
      if (outcome.context === "") {
        return { action: "continue" };
      }
      return { action: "transform", text: `${event.text}\n\n${outcome.context}` };
    }
    promptContext = outcome.context;
    return { action: "continue" };
  });

  pi.on("before_agent_start", async (event) => {
    if (event.messageType !== "user" || promptContext === "") {
      return undefined;
    }
    const content = promptContext;
    promptContext = "";
    return { message: message(content, false) };
  });

  pi.on("tool_call", async (event, ctx) => {
    const input = {
      ...common(ctx),
      tool_name: event.toolName === "bash" ? "Bash" : event.toolName,
      tool_input: event.input,
      tool_use_id: event.toolCallId,
    };
    const outcome = await runEvent(config, "PreToolUse", namesOf("PreToolUse", event.toolName, ctx), input, ctx);
    if (outcome.block !== undefined) {
      return { block: true, reason: outcome.block };
    }
    const updated = outcome.updatedInput;
    if (updated !== null && typeof updated === "object" && !Array.isArray(updated)) {
      for (const key of Object.keys(event.input)) {
        delete event.input[key];
      }
      Object.assign(event.input, updated);
    }
    return undefined;
  });

  pi.on("tool_result", async (event, ctx) => {
    const input = {
      ...common(ctx),
      tool_name: event.toolName === "bash" ? "Bash" : event.toolName,
      tool_input: event.input,
      tool_use_id: event.toolCallId,
      tool_response: { content: event.content, isError: event.isError },
    };
    const outcome = await runEvent(config, "PostToolUse", namesOf("PostToolUse", event.toolName, ctx), input, ctx);
    const added = [outcome.context, outcome.block].filter((text) => text !== undefined && text !== "");
    if (added.length === 0) {
      return undefined;
    }
    return { content: [...event.content, { type: "text", text: added.join("\n") }] };
  });

  pi.on("agent_before_settle", async (event, ctx) => {
    if (event.outcome !== "completed") {
      return undefined;
    }
    const input = { ...common(ctx), stop_hook_active: stopActive };
    const outcome = await runEvent(config, "Stop", null, input, ctx);
    stopActive = outcome.block !== undefined;
    if (!stopActive) {
      return undefined;
    }
    return {
      entries: [{ type: "custom_message", ...message(outcome.block, true) }],
      continue: true,
    };
  });

  pi.on("session_shutdown", async () => {
    killRunning();
  });
};
