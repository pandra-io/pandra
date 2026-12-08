# The pinned fnox

Pandra reads 1Password, Bitwarden, and AWS Secrets Manager through fnox 1.48.0, which it downloads on first use to `<data>/tools/fnox/1.48.0/fnox` and checks against the SHA-256 values below, copied into `src/fnox/pin.rs`.

Recorded on 2026-11-11 from the release tag `v1.48.0` of <https://github.com/jdx/fnox>.

| Asset | SHA-256 | Members |
|---|---|---|
| [fnox-aarch64-apple-darwin.tar.gz](https://github.com/jdx/fnox/releases/download/v1.48.0/fnox-aarch64-apple-darwin.tar.gz) | `1b81153805a485072ecbeb14b2b2aaa24a9bfeb467002a7d725cbfc01cbb1811` | `fnox` (regular file, 0755) |
| [fnox-x86_64-apple-darwin.tar.gz](https://github.com/jdx/fnox/releases/download/v1.48.0/fnox-x86_64-apple-darwin.tar.gz) | `9c6f18cd64036d29d960b076aa635b637260c6b4b21a7bef92fb8ce06c4bc34c` | `fnox` (regular file, 0755) |
| [fnox-aarch64-unknown-linux-musl.tar.gz](https://github.com/jdx/fnox/releases/download/v1.48.0/fnox-aarch64-unknown-linux-musl.tar.gz) | `1138ba8b1b51d8a5f842c7f67ecf1f758e4b8be66e296260df9e99e9b466c65f` | `fnox` (regular file, 0755) |
| [fnox-x86_64-unknown-linux-musl.tar.gz](https://github.com/jdx/fnox/releases/download/v1.48.0/fnox-x86_64-unknown-linux-musl.tar.gz) | `d9da29473e94a3b9f3b65109657c6980d6a2c7c6fa59e10703dc5b713a5d9ce7` | `fnox` (regular file, 0755) |

The values are the SHA-256 of the archives downloaded from the URLs above, cross-checked against GitHub's release asset digests (`gh release view v1.48.0 -R jdx/fnox --json assets -q '.assets[] | .name + " " + .digest'`) on 2026-11-11.

## Recorded reports

`scenarios/` holds fnox 1.48.0's standard error and exit status for the failures Pandra classifies, as `ToolScenario` files of the fake tool, so the tests read the reports the pinned binary prints rather than invented ones. They were captured with the x86_64 Linux binary, `-c <file> --non-interactive --no-daemon get PANDRA_VALUE`, standard error not a terminal, and the environment cleared but for `HOME`, `PATH`, and `FNOX_CONFIG_DIR`:

- 1Password (`type = "1password"`, `op://Private/GitHub/token`): a shell script on `PATH` as `op` printing a message of `op` 2.x and exiting 1, for not signed in (`onepassword-auth-failed`), a missing item (`onepassword-item-missing`), and a quoted reference whose name holds sign-in words (`onepassword-quoted-reference`); no `op` on `PATH` (`onepassword-cli-not-found`).
- Bitwarden (`type = "bitwarden"`, item `GitHub`, `BW_SESSION=s`): the same script as `bw`, printing `bw`'s messages `Not found.` (`bitwarden-not-found`), `You are not logged in.` (`bitwarden-not-logged-in`), and `Vault is locked.` (`bitwarden-vault-locked`); no `bw` on `PATH` (`bitwarden-cli-not-found`).
- AWS Secrets Manager (`type = "aws-sm"`, `region = "us-east-1"`, `endpoint` a local HTTP server answering `GetSecretValue` with AWS's `ResourceNotFoundException` JSON): dummy keys in `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` for the missing secret (`aws-secret-not-found`), and no credentials with `AWS_EC2_METADATA_DISABLED=true` (`aws-auth-failed`).

Not recorded: a locked 1Password (`op` has no lock of its own), a missing `BW_SESSION` (Pandra refuses before fnox runs), and an AWS throttling or network failure (classified as any other failure). A 1Password item missing is `cli_failed`, not `secret_not_found`: fnox does not tell it from other `op` failures, and Bitwarden's `Vault is locked.` is `cli_failed` because fnox matches `vault is locked` in lower case only.

## Updating the pin

1. Set `FNOX_VERSION` and `MIN_FNOX_VERSION` in `src/fnox/pin.rs`.
2. Download the four assets of the new tag, compute their SHA-256 (`shasum -a 256`), and compare them with GitHub's asset digests (the `gh release view` command above); stop if they differ.
3. List each archive's members (`tar tzvf`); stop if one has no regular file named `fnox`.
4. Replace the digests in `src/fnox/pin.rs` and the table above.
5. Record the reports in `scenarios/` again as described above, and run the tests and the ignored `real_fnox_prints_value_and_newline` test.
