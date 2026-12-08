// Pandra's extension for Pi's terminal interface, which a TUI run of Pandra loads with `-e`.
//
// It reports each conversation's start to the run's owner, asks it before a switch to another
// session and before each turn, and sends the run's first prompt as text, through the same hook
// as the other harnesses: `pandra __tui-hook pi <event>`, with a JSON payload on its standard
// input that names the session file and never holds the prompt. Only an exit of 0 lets the switch
// or the turn go on; any other outcome cancels it and shows the hook's reason. Pi loads the
// extension again for every session, so it keeps no state of its own.

"use strict";

const { execFile } = require("node:child_process");
const { readFileSync } = require("node:fs");

// The longest the hook may take, in milliseconds, before the extension stops it and blocks.
const TIMEOUT_MS = 15000;

// The reason shown when the hook gave none.
const UNCHECKED = "Pandra could not check this conversation";

// Runs the hook for `event` with `payload`, and resolves to null when it allows, or else to the
// reason to show.
function hook(event, payload) {
  return new Promise((resolve) => {
    let child;
    try {
      child = execFile(
        process.env.PANDRA_BIN,
        ["__tui-hook", "pi", event],
        { timeout: TIMEOUT_MS },
        (error, _stdout, stderr) => {
          if (!error) {
            resolve(null);
            return;
          }
          resolve(String(stderr).trim() || UNCHECKED);
        },
      );
    } catch (_error) {
      // No binary named, for one.
      resolve(UNCHECKED);
      return;
    }
    // A hook that is gone before it read its input still answers through its exit, and one
    // started without a pipe (no descriptors left) through the error its exit reports.
    child.stdin?.on("error", () => {});
    child.stdin?.end(JSON.stringify(payload));
  });
}

// Shows `reason`, when the session can still show it: Pi lets a turn through when a handler
// throws, which showing does once the user left the session.
function show(ctx, reason) {
  try {
    ctx.ui.notify(reason, "error");
  } catch (_error) {
    // The refusal stands without its message.
  }
}

// Asks the hook for `event` with `payload`, and returns `refusal` with the reason shown when it
// does not allow; nothing otherwise.
async function gate(ctx, event, payload, refusal) {
  const reason = await hook(event, payload);
  if (reason === null) {
    return undefined;
  }
  show(ctx, reason);
  return refusal;
}

module.exports = function (pi) {
  pi.on("session_start", async (event, ctx) => {
    // A reload keeps the conversation.
    if (event.reason === "reload") {
      return;
    }
    const sessionFile = ctx.sessionManager.getSessionFile();
    const reason = await hook("session-start", {
      event: "session_start",
      sessionFile,
      reason: event.reason,
    });
    if (reason !== null) {
      show(ctx, reason);
    }
    // The run's first prompt, once per start of Pi, as text: no command or template expands.
    const promptFile = process.env.PANDRA_PI_PROMPT_FILE;
    if (event.reason !== "startup" || !promptFile) {
      return;
    }
    let prompt;
    try {
      prompt = readFileSync(promptFile, "utf8");
    } catch (error) {
      show(ctx, `Pandra could not read the first prompt: ${error.message}`);
      return;
    }
    pi.sendUserMessage(prompt);
  });

  // `/new` and `/resume`: a resume names the session it switches to, which the owner checks.
  pi.on("session_before_switch", async (event, ctx) =>
    gate(
      ctx,
      "switch",
      { event: "session_before_switch", sessionFile: event.targetSessionFile, reason: event.reason },
      { cancel: true },
    ),
  );

  // `/fork` and `/clone`: the new session reports itself when it starts.
  pi.on("session_before_fork", async (_event, ctx) =>
    gate(ctx, "switch", { event: "session_before_fork" }, { cancel: true }),
  );

  // Every turn, the first prompt's included, in the session it is typed in.
  pi.on("input", async (_event, ctx) =>
    gate(
      ctx,
      "prompt",
      { event: "input", sessionFile: ctx.sessionManager.getSessionFile() },
      { action: "handled" },
    ),
  );
};
