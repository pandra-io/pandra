# Recorded Claude Code releases

Release manifests from Claude Code's official release bucket, committed byte for byte. This is the body the bucket served; `tests/it/release.rs` reads it to check `release::verify_manifest` against a real manifest, and `pandra-test-support`'s fake release server copies its keys.

| File | Upstream | Fetched | SHA-256 |
|---|---|---|---|
| `2.1.311/manifest.json` | <https://downloads.claude.ai/claude-code-releases/2.1.311/manifest.json> | 2026-11-12 | `d456e7293d621e6e09dd73b1d2a112bef62dae08d1ee44c1065356e64da65c0d` |

To check a file, compare `shasum -a 256 <file>` with the table.
