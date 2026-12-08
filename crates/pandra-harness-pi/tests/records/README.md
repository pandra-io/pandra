# Pi session files

Pi's own records of conversations (`sessions/<id>.jsonl` in its home, version 3), which `tests/it/record.rs` reads line by line through the adapter's record reader. Each directory holds the session files of one Pi version.

## 1.5.2

Recorded on 2026-11-17 with Pi 1.5.2 as [the transcripts](../transcripts/README.md) were, offline, with no login and no model request leaving the machine: the same command, with `--provider script --model thinker --thinking high -e <scratch>/e/branch.ts`, in a scratch workspace holding a 1×1 PNG `pic.png`. `<scratch>/home/models.json` defines one provider, `script`, with the dummy key `dummy-key`, the API `openai-completions`, the base URL `http://127.0.0.1:18087/script/v1`, and the model `thinker` (reasoning, text and image input).

The local stand-in of the OpenAI chat completions API answered by the request's last message (a user message that carries a tool result's image counts as that result): to the prompt `Look around and answer`, the reasoning `I should look first.` (`reasoning_content`) and a `bash` call `call_bash` of `ls missing-dir`; to the result of `call_bash`, a `read` call `call_read` of `pic.png`; to any other result, the answer `Nothing is there.`; and to any other prompt, `Still nothing.`.

The driver, as the transcripts' driver, sent in order: the prompt `Look around and answer`; the RPC commands `bash` of `echo from rpc` and of `ls missing-dir`; the prompt `/branch`, which the extension below handles by moving the session's leaf to before the first prompt without a summary; and the prompt `Look again`, which Pi appended as a new branch.

```ts
export default function (pi: any) {
  pi.registerCommand("branch", {
    description: "Go back to before the first prompt",
    handler: async (_args: string, ctx: any) => {
      const first = ctx.sessionManager.getEntries().find((e: any) => e.type === "message" && e.message.role === "user");
      await ctx.navigateTree(first.id, { summarize: false });
    },
  });
}
```

| File | How it was written | What it shows |
|---|---|---|
| `session.jsonl` | The session file of the run above. | The header, a model and a thinking level change, the system prompt Pi records as a `system` message, the prompt, the thinking and the `bash` call that fails, the `read` call whose result holds an image, the answer, two `bashExecution` messages (exit codes 0 and 2), and, on the branch from before the first prompt, `Look again` and its answer. |
| `edits.jsonl` | Written by hand, each line in the shape of the recorded lines or of Pi's `docs/message-types.md` and `docs/session-format.md`. | Lines no recording here produces: a prompt as a string; a prompt with an image; an assistant message with blank thinking, a text, a blank text, a call of a tool Pi does not have, and a `grep` call; a result of two text blocks; a cancelled `bashExecution` without an exit code; `custom`, `branchSummary`, and `compactionSummary` messages; a role no version writes; `compaction`, `branch_summary`, `custom_message`, and `label` entries; a line that is not JSON; a JSON array; a prompt that is a number; a result whose `isError` is not a boolean; a prompt whose entry's `timestamp` does not read; an aborted and an errored assistant message, each with a text and a tool call; a cancelled `bashExecution` with exit code 0; a prompt of an empty text and an image; and a read of a skill's `SKILL.md` by a `read` call and by a `bashExecution`. |

The reductions: the workspace is `/w`. In the `system` message, which the reader shows nothing for, every string longer than 200 characters is replaced by `[reduced]`, which leaves out Pi's instructions, its tool descriptions, and the path of its package; that line is written again compactly. The other lines are as Pi wrote them.
