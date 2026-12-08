# Pi release files

Files of Pi's GitHub releases (`earendil-works/pi`) that `tests/it/release.rs` checks the adapter against.

| File | Upstream | SHA-256 | Fetched |
|---|---|---|---|
| `1.5.2/SHA256SUMS` | https://github.com/earendil-works/pi/releases/download/v1.5.2/SHA256SUMS | 81ae42dab12ec3ffbe0d2e067d82b9de6d11903792cdc3a442ae7500b1a16e2b | 2026-11-12 |

The archive `pi-linux-x64.tar.gz` of the same release was downloaded once on 2026-11-12 to confirm its line (`811c6f2c...`), its layout (`pi/pi`, `pi/package.json`, 234 entries, 59 MB compressed), and that `pi/pi --version` prints `1.5.2`; it is not kept.
