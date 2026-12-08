# What `op` and `bw` print

Scenarios of the fake tool standing in for the 1Password CLI (`op` 2.x) and the Bitwarden CLI (`bw`), as the pinned fnox runs them: `op read --no-newline REFERENCE [--account ACCOUNT]` and `bw get FIELD ITEM --session SESSION`. Each answers any call whose arguments start with its first word, with what the real CLI prints on standard output or standard error, and its exit status. `store_tool_scenario` in `src/store_tools.rs` loads them for tests, and the verify skill copies them beside the fake tool (`.agents/skills/pandra-verify/journeys/secrets.md`).

| File | The CLI's answer |
| --- | --- |
| `op-read.json` | the field's value, `dummy-op-value-11`: alone with `--no-newline`, and with a newline after it without, as `op read` prints it (fnox's own stub of `op` in its `test/onepassword_environment.bats` does the same) |
| `op-not-signed-in.json` | `op`'s message when no account is signed in, exit 1 |
| `op-item-missing.json` | `op`'s message for an item that is not in the vault, exit 1 |
| `bw-get.json` | the field's value, `dummy-bw-value-12` |
| `bw-locked.json` | `Vault is locked.`, exit 1 |
| `bw-not-found.json` | `Not found.`, exit 1 |
| `bw-not-logged-in.json` | `You are not logged in.`, exit 1 |

The messages are those of `op` 2.x and `bw` as fnox 1.48.0 classifies them; the reports fnox prints for them are recorded in `crates/pandra-secrets/data/fnox/scenarios/`.
