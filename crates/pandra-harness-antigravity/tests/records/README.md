# Antigravity CLI transcripts

`agy`'s own records of conversations (`antigravity-cli/brain/<id>/.system_generated/logs/transcript_full.jsonl` in its `--gemini_dir` folder), which `tests/it/record.rs` reads line by line through the adapter's record reader. Each directory holds the transcripts of one `agy` version.

## 1.5.24

Recorded on 2026-12-04 with `agy` 1.5.24 on Linux, over `agy acp` with the model `gemini-4-neon-medium`: a scratch home holding a copy of a Google login, and a workspace holding `calc.py`.

| File | How it was written | What it shows |
|---|---|---|
| `review.jsonl` | The prompt `Review calc.py for bugs. Do not change any file.`, with an answer tool of the time (`pandra-answer`, its tool `submit_answer`) among the session's servers. | A prompt and the metadata `agy` wraps around it, a `read_file` call and its result, thinking and an MCP call whose arguments hold an array, the call's result, thinking without text, the system's error message, and the closing text. |
| `denied.jsonl` | A prompt that asks to run `touch acp-marker`, with a client that refused the command's permission request. | A `run_command` call and its result with `status` `ERROR` and the refusal in `error`. |

The reductions: in `review.jsonl`, the workspace's path is `/w`. The files are otherwise as `agy` wrote them; they hold no token, email, or account ID.
