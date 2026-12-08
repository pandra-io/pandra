# Codex release files

What `tests/it/release.rs` reads as a release's checksum file, downloaded as data.

| File | Upstream URL | SHA-256 |
|---|---|---|
| `0.167.1/codex-package_SHA256SUMS` | https://github.com/openai/codex/releases/download/rust-v0.167.1/codex-package_SHA256SUMS | `ffac908b7df225adb0600050c9e2b67a31e78ad41aec6d1dd057b9a87e6b4cfb` |

Downloaded on 2026-11-12. Its line for `codex-package-x86_64-unknown-linux-musl.tar.gz` matched the SHA-256 of that archive downloaded beside it, whose `codex-package.json` names version `0.167.1`, target `x86_64-unknown-linux-musl`, and entrypoint `bin/codex`, and which holds `bin/codex-code-mode-host` and `codex-path/rg`.
