# Real stores for the ignored tests

`cargo xtask stores` runs the ignored tests of `pandra-secrets` against real stores, all on loopback with dummy values, and CI's `stores` job runs it on every CI run, so these tests are never only skipped. `start DIR` starts the stores and writes what the tests need to `DIR/env`; `stop DIR` stops them by the PIDs and container it kept. The verify skill uses the same scripts (`.agents/skills/pandra-verify/journeys/secrets.md`).

| Store | What runs | What the tests read |
| --- | --- | --- |
| The Linux keychain | a session bus of its own, and GNOME Keyring with an unlocked login collection | `DBUS_SESSION_BUS_ADDRESS` |
| AWS Secrets Manager | [AWS Emulator](https://github.com/aws/aws-emulator) on a free port, with `-a off` (no signature checks) and `-t off` (no telemetry), and two secrets created through its API: a string and a JSON object | `AWS_ENDPOINT_URL`, a certificate bundle with the emulator's certificate, and the secrets' ARNs |
| Bitwarden | [Vaultwarden](https://github.com/dani-garcia/vaultwarden), a Bitwarden-compatible server, in Docker over TLS with the test certificate of `crates/pandra-test-support/data/tls`; an account registered by `register-vaultwarden.py`, since `bw` has no register command; and one item, logged in and created with the real `bw` | `BW_SESSION`, `BITWARDENCLI_APPDATA_DIR`, `NODE_EXTRA_CA_CERTS`, and the directories of `bw` and `node` |

The tests also download and verify the pinned fnox, so they need the network to github.com.

## Programs

`start` checks each and names how to install it when it is missing. CI pins the same versions (`.github/workflows/ci.yml`).

- `dbus-daemon`, `dbus-send`, `gnome-keyring-daemon`, `secret-tool`, `curl`: `apt-get install -y dbus gnome-keyring libsecret-tools curl`.
- AWS Emulator 1.0.382: the Debian package `https://downloads.aws.com/aws-emulator/packages/aws-emulator/LTS/aws-emulator_1.0.382-1_amd64.deb`, SHA-256 `2bd8ace6e2ae46dff07a86b998ed0acbdf64cedfec2401b6691e866a1730805b`, which was also checked against AWS's signature (`.sig` beside it, key fingerprint `98BC F336 A3BE 53B7 34E9 67C5 2E5B F49B D940 F624`) on 2026-11-14. Then `apt-get install -y ./aws-emulator_1.0.382-1_amd64.deb`.
- Docker, with its daemon running. Vaultwarden 1.37.5 is pulled by digest (`start`).
- The Bitwarden CLI 2026.10.1: `npm install --global @bitwarden/cli@2026.10.1`. Older Vaultwarden releases lack the login path this `bw` uses.
- Python 3 with the `cryptography` package, for the registration; `PANDRA_TEST_PYTHON` names another interpreter, such as a virtual environment's.
