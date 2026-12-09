# MicroVM journeys

`mac`: what only the signed binary on a Mac with Apple Silicon shows of a run on the microVM backend, where the fake harness runs in the guest. The tests own the rules and these journeys do not repeat them: the plan, the preflight, and the start (`crates/pandra-ops/tests/it/vm_*.rs`), and the machine itself in `pandra-vm`'s `#[ignore]` boot tests. The spec is the VM specification.

Setup, once per Mac: `rustup target add aarch64-unknown-linux-musl`, zig on `PATH`, and `cargo install --locked cargo-zigbuild`. Then, from the checkout's root:

1. Build the guest's binaries: `cargo zigbuild --locked --release --target aarch64-unknown-linux-musl -p pandra-cli --bin pandra` gives `G=$T/aarch64-unknown-linux-musl/release/pandra`, where `T=$(cd "${CARGO_TARGET_DIR:-$PWD/target}" && pwd)` is Cargo's build directory, and the same with `-p pandra-test-support --bin pandra-fake-harness` gives the Linux fake harness `F` beside it. A build that is not a release takes no guest from a release, and the sandbox's `bin/pandra` lies nowhere near `G`, so the configuration names `G`; journey 9a runs without it.
2. `RUN=$(H launch)`, then `cargo xtask sign "$RUN/bin/pandra"`, and `H doctor "$RUN"` passes. `RUNC=$(cd "$RUN" && pwd -P)` is the run directory with its links resolved: `$TMPDIR` is under `/var`, a link to `/private/var`, and the guest sees the workspace only at its canonical path.
3. `printf CANARY-KEY-5b1d > "$RUN/canary"` and `H servers "$RUN" --git --mcp-server x-api-key:"$RUN/canary"`, then `source "$RUN/servers/servers.env"` and `cat /etc/ssl/cert.pem >> "$CA_FILE"`: with the MCP server, `H cli` gives Pandra `SSL_CERT_FILE="$CA_FILE"`, which Pandra then trusts in place of the system's authorities, so without them it cannot fetch the image from `ghcr.io`. `PORT` is the port of `MCP_SERVER_HTTP_URL`, the fake remote MCP server, which journey 6 sends a placeholder to. `g` is the `git` of [servers.md](servers.md) journey 3. `S=$GIT_ROOT/acme/plugins.git` is the plugin repository of [servers.md](servers.md) journey 8 at its tag `v2`: made with `g init -q -b main "$S"`, it holds `tools/.claude-plugin/plugin.json` and `tools/skills/greet/SKILL.md` (`name: greet`, a `description`), committed and tagged `v1`, then `tools/skills/lint/SKILL.md` (`name: lint`, a `description`, and `allowed-tools: Bash(cargo clippy:*)`) with the manifest's `version` at `1.1.0`, committed and tagged `v2`.
4. `W=$RUN/work/app` is made with `g init -q -b main "$W"` and `H cli "$RUN" init --dir "$W" -- init`, then `H cli "$RUN" add --dir "$W" -- add --plugin $GIT_URL/acme/plugins.git//tools@v2`, a `.gitignore` of `.fake/`, and one commit. `mkdir -p "$W/.fake"` makes the directory the fake harness's files go in.
5. `$RUN/config/pandra/config.toml` holds `[vm]` with `guest = "<G>"`, `[harnesses.claude-code]` with `version = "2.1.285"`, the version the fake harness's scenarios report, and `[defaults.env]` with `FAKE_HARNESS_DIR = "<RUNC>/work/app/.fake"`, each path written out. The fake harness in the guest reads its scenario from that directory and writes its record there.
6. `F` is the managed `claude-code` of that version for the guest: `mkdir -p "$RUN/data/pandra/harnesses/claude-code/2.1.285-linux-arm64"`, and `F` copied there as `claude`. No `[vm] kernel` is needed while the pinned packages are fetched without a login.

`N` is the count of the framework's VM processes, `pgrep -f '^/System/Library/Frameworks/Virtualization.framework/.*/com.apple.Virtualization.VirtualMachine' | wc -l`: macOS's `pgrep` has no `-c`, and a pattern without the leading path also counts the shell whose command holds it. A step that waits for the guest waits for a marker file the guest's scenario creates, never for `ps --json` showing the session `active`, which it does before the machine starts.

## 1. A dry run of a VM run starts no machine

When the change touches the dry run's `Backend` section or what a VM run checks before it starts. It runs before the first VM run, so the kernel and the image are not fetched yet.

1. Copy [claude-answer.json](../scenarios/claude-answer.json) to `$W/.fake/claude.scenario.json`, so a harness the dry run started would play it and leave its record, `claude.record.jsonl`, beside it. Take `N`, `H cli "$RUN" vm-dry-ps0 -- ps -a -q`, and a listing: in `$RUN`, `find config data state cache work/app -path work/app/.git -prune -o -print | LC_ALL=C sort`, the SHA-256 of `work/app/pandra.toml`, `work/app/pandra.lock`, and `config/pandra/config.toml`, and `ls work/app/.fake`, which lists only `claude.scenario.json`.
2. `H cli "$RUN" vm-dry --dir "$W" -- run . --backend vm --dry-run --prompt hi` prints `Run plan for . (nothing was started)` and a `Backend` section: `Backend     vm`, then, each on its own line in the value column, `image ghcr.io/pandra-io/vm-base@sha256:<64 hex digits>`, `kernel 6.18.65`, `cpus 4`, `memory 4GiB`, and `harness claude-code 2.1.285 (linux-arm64)`. Before its last line, `Ready to run.`, it prints `Checked when the run starts: model and effort support, secret values, kernel 6.18.65, image ghcr.io/pandra-io/vm-base@sha256:<64 hex digits>`, which names the parts the run would fetch.
3. The count of the framework's VM processes is `N` again, `H cli "$RUN" vm-dry-ps -- ps -a -q` prints what `vm-dry-ps0` printed, and the listing of step 1 is the same, with no `claude.record.jsonl` in `$W/.fake`: the dry run fetched nothing, made no disk, wrote no lockfile, and started no fake harness.

## 1a. A first TUI run shows its download until the harness takes the terminal

When the change touches what a TUI run draws before its harness starts, or how a VM's parts are fetched. It runs after journey 1 and before any other VM run, so the kernel and the image are fetched here.

1. `F=$W/.fake`. `$F/claude.scenario.json` is [claude-tui.json](../scenarios/claude-tui.json) with the `version` `2.1.285 (Claude Code)`. Record `H cli "$RUN" tui-fetch-ps0 -- ps -a -q`. With `L=tui-fetch-stop-$(date +%s%N)` and the `ask` function of [typing into a terminal](../references/terminal.md), `(ask 'layer 2 of 2' && printf '\003'; sleep 5) | H cli "$RUN" "$L" --dir "$W" --pty --cols 120 -- run . --backend vm --tui` exits 130. Its `terminal` shows `Fetching kernel 6.18.65` with a bar, its percentage, and its sizes, such as `███░░░░░░░░░░░░░░░░░ 17% 1.7 MiB / 9.8 MiB`, then `✓ Fetched kernel 6.18.65`, `Fetching image ghcr.io/pandra-io/vm-base, layer 1 of 2` with its bar, and `✓ Fetched image ghcr.io/pandra-io/vm-base, layer 1 of 2`, then `✗ Fetching image ghcr.io/pandra-io/vm-base, layer 2 of 2`, which the Ctrl-C ends before its bytes show, and an `interrupted` error, and no `FAKE-TUI` line. `H cli "$RUN" tui-fetch-ps1 -- ps -a -q` prints what `tui-fetch-ps0` printed, and `$F/claude.record.jsonl` does not exist: Ctrl-C during the download stopped the run before its harness started.
2. `H cli "$RUN" tui-fetch --dir "$W" --pty --cols 120 -- run . --backend vm --tui < /dev/null` exits 0. Its `terminal` shows, in order: `✓ Fetched kernel 6.18.65` or no kernel line, since step 1 kept the kernel; for each of the two layers, `Fetching image ghcr.io/pandra-io/vm-base, layer N of 2`, with a bar, its percentage, and its sizes, then `✓ Fetched image ghcr.io/pandra-io/vm-base, layer N of 2`; `✓ Prepared image ghcr.io/pandra-io/vm-base`; `  Session:  <12 hex digits> (app)`, `  VM:` and `  Network:`, each two spaces in; `Starting claude-code 2.1.285 (linux-arm64)` while the VM boots, then `✓ Started claude-code 2.1.285 (linux-arm64)`; and `FAKE-TUI: the fake harness interface is open`. Between the settled `Started` line and `FAKE-TUI` the file holds no byte other than the escape that shows the cursor (`cat -v` shows `^[[?25h`), and after `FAKE-TUI` only lines that start at the start of their line, such as `To resume this session:`: no phase line or spinner is drawn over the harness or after it exits.

## 2. A namespaced skill loaded in a VM

When the change touches how a run's skills reach the guest, or how a VM run reports the skills it loaded.

1. `rm -f "$W/.fake/lint-skill.md"`, since an earlier run leaves that copy read-only, and copy [claude-vm-skill-load.json](../scenarios/claude-vm-skill-load.json) to `$W/.fake/claude.scenario.json`. It first copies the plugin's `lint` skill as the guest sees it, `${env:CLAUDE_CONFIG_DIR}/skills/plugin_tools/skills/lint/SKILL.md`, to `$W/.fake/lint-skill.md`, and exits 97 before its first answer when that file is missing. Then it records a `Skill` call with `"skill":"tools:lint"`.
2. `H cli "$RUN" vm-skill --dir "$W" -- run . --backend vm --headless --prompt hi` prints `VERIFY-PANDRA-OK` on stdout. Its stderr has `Session:  <12 hex digits> (app)`, then `VM:       ghcr.io/pandra-io/vm-base, 4 CPUs, 4GiB memory` (less on a Mac with fewer CPUs or less memory) and `Network:  minimal (1 destination)`, and last `Skills loaded:      tools:lint` and `Skills not loaded:  tools:greet`.
3. `g -C "$S" show v2:tools/skills/lint/SKILL.md | cmp - "$W/.fake/lint-skill.md"` exits 0: the guest read the plugin's own `lint` skill, whose text no other skill's file has, so a namespaced skill is reported as loaded in a VM only when its prepared file reached the guest.

Journeys 3 to 6a run commands in the guest: copy [claude-vm-guest-command.json](../scenarios/claude-vm-guest-command.json) to `$W/.fake/claude.scenario.json` once, then, before each run, write the commands to `$W/.fake/guest.sh` and `rm -f "$W/.fake/guest.done"`. The run's answer waits for the script to end, and `$W/.fake/guest.txt` holds what it printed.

## 3. A preset from the configuration reaches the VM

When the change touches the network presets, `policy.network-preset`, or how a VM run reads the configuration's policy.

1. `H cli "$RUN" vm-preset-set --dir "$W" -- config set policy.network-preset balanced` prints `set policy.network-preset = "balanced"`.
2. `guest.sh` is `curl -sS -o /dev/null -w '%{http_code}\n' https://github.com`. `H cli "$RUN" vm-preset --dir "$W" -- run . --backend vm --headless --prompt hi` prints `VERIFY-PANDRA-OK`, its stderr has `Network:  balanced (<n> destinations)` after the `VM:` field, and `guest.txt` is `200`.
3. `guest.sh` is `mkdir -p /home/agent/np && cd /home/agent/np && npm install left-pad; echo "exit=$?"`. `H cli "$RUN" vm-preset-npm --dir "$W" -- run . --backend vm --headless --prompt hi` prints `VERIFY-PANDRA-OK`, and the last line of `guest.txt` is `exit=0`.
4. `H cli "$RUN" vm-preset-unset --dir "$W" -- config unset policy.network-preset` prints `unset policy.network-preset`, so the next journeys run under `minimal`.

## 4. A refused destination, the end-of-run list, an approval, and its removal

When the change touches what a VM run refuses, the warning it prints, the list of refused destinations at the end of a run, or how `pandra policy` allows a destination, or takes one back, while a run goes on.

1. `guest.sh` is `curl -sS https://example.com; echo "exit=$?"`. `H cli "$RUN" vm-refused --dir "$W" -- run . --backend vm --headless --prompt hi` prints `VERIFY-PANDRA-OK`. Its stderr has `Network:  minimal (1 destination)` after the `VM:` field, one line `warning: refused the lookup of example.com: the name is not allowed`, and last the list: `refused 1 destination:`, `  example.com`, `    To allow it for this session:`, and `      pandra policy allow host ID example.com`, where `ID` is the session's full ID, 32 hex digits that start with the 12 of the `Session:` field.
2. `guest.txt` is `curl: (6) Could not resolve host: example.com` and `exit=6`.
3. `guest.sh` tries `example.com` until it is reached, at most 60 times, and marks each refused try, so the run ends by itself even when the approval does not reach the running VM:

   ```sh
   n=0
   until curl -sS -m 5 -o /dev/null -w '%{http_code}\n' https://example.com; do
     touch "$FAKE_HARNESS_DIR/refused"; n=$((n + 1)); [ "$n" -lt 60 ] || exit 1; sleep 1
   done
   ```

   Remove `$W/.fake/refused`, then start `H cli "$RUN" vm-approve --dir "$W" -- run . --backend vm --headless --prompt hi` in the background with its output in `$RUN/vm-approve.out`, and keep its PID. Wait at most 3 minutes, which the guest's boot fits in, until `$W/.fake/refused` exists. When the PID exits first, or the time runs out, the step fails: stop a run that is still alive with `H cli "$RUN" vm-approve-stop -- session stop ID`, with `ID` as below, and keep `$RUN/vm-approve.out` as the evidence. `ID` is the line `H cli "$RUN" vm-approve-ps -- ps -q` prints, and `H cli "$RUN" vm-allow -- policy allow host ID example.com` prints `allowed example.com:443` while the run goes on.
4. The guest's next try reaches `example.com`: the run ends within 7 minutes of the approval, the most the guest's 60 tries take, its PID's exit code is 0, `$RUN/vm-approve.out` has `VERIFY-PANDRA-OK`, and the last line of `guest.txt` is `200`. A run whose guest gave up fails the step: it ends too, and its last line of `guest.txt` is `000`. A run still alive after 7 minutes fails the step, and is stopped with `vm-approve-stop` as step 3 says.
5. `guest.sh` reaches `example.com`, marks it, tries it until it is refused, at most 60 times, and then shows the refusal:

   ```sh
   curl -sS -m 5 -o /dev/null -w '%{http_code}\n' https://example.com
   touch "$FAKE_HARNESS_DIR/reached"
   n=0
   while curl -sS -m 5 -o /dev/null https://example.com 2>/dev/null; do
     n=$((n + 1)); [ "$n" -lt 60 ] || exit 1; sleep 1
   done
   curl -sS https://example.com; echo "exit=$?"
   ```

   Remove `$W/.fake/reached`, then start `H cli "$RUN" vm-remove-run --dir "$W" -- resume ID --headless --prompt hi` in the background with its output in `$RUN/vm-remove.out`, `ID` the session of step 3, and keep its PID. Wait at most 3 minutes until `$W/.fake/reached` exists; when the PID exits first or the time runs out, the step fails, and a run still alive is stopped with `H cli "$RUN" vm-remove-stop -- session stop ID`. Then `H cli "$RUN" vm-remove -- policy remove host ID example.com` prints `removed example.com:443` while the run goes on.
6. The run ends within 7 minutes of the removal, its PID's exit code is 0, `$RUN/vm-remove.out` has `VERIFY-PANDRA-OK`, and `guest.txt` is `200`, then `curl: (6) Could not resolve host: example.com` and `exit=6`: the guest's next lookup after the removal was refused. A run still alive after 7 minutes fails the step, and is stopped with `vm-remove-stop`. `H cli "$RUN" vm-remove-list -- policy list ID` prints no `example.com:443` line, and `H cli "$RUN" vm-remove-again -- policy remove host ID example.com` exits 2 with `session <12 hex digits> has no approval of example.com:443; only a destination approved for the session can be removed` on stderr.

## 5. A published port

When the change touches `--publish`, `vm.ports`, or what a VM run does when a host port is busy.

1. Take `N`. `guest.sh` starts the base image's Python as a web server in the workspace and waits until a file `stop` exists:

   ```sh
   cd "$FAKE_HARNESS_DIR/.." && "$(uv python find)" -m http.server 3000 >/dev/null 2>&1 &
   until curl -s -o /dev/null http://127.0.0.1:3000; do sleep 0.2; done
   touch "$FAKE_HARNESS_DIR/listening"
   until [ -e "$FAKE_HARNESS_DIR/stop" ]; do sleep 0.2; done
   ```

   Remove `$W/.fake/listening` and `$W/.fake/stop`, then start `H cli "$RUN" vm-publish --dir "$W" -- run . --backend vm --headless -p 3000:3000 --prompt hi` in the background with its output in `$RUN/vm-publish.out`, and keep its PID.
2. Once `$W/.fake/listening` exists, `curl -sS http://127.0.0.1:3000` on the Mac prints the directory listing of `$W`, with `pandra.toml` in it, while the run goes on.
3. Take the SHA-256 of `$W/.fake/claude.record.jsonl` and `H cli "$RUN" vm-ps0 -- ps -a -q`. Then `H cli "$RUN" vm-publish-busy --dir "$W" -- run . --backend vm --headless --json -p 3000:3000 --prompt hi` exits 1, and its stdout has an `error` event with the `code` `vm_port_in_use`, a `message` that names `127.0.0.1:3000`, and one `remediation` whose `command` is `pandra run . --backend vm --publish PORT:3000 --headless --prompt hi`. The record's SHA-256 is the same, and `H cli "$RUN" vm-ps -- ps -a -q` prints what `vm-ps0` printed: the second run started no harness and left no session.
4. `touch "$W/.fake/stop"`: the first run ends, its PID's exit code is 0, `$RUN/vm-publish.out` has `VERIFY-PANDRA-OK`, and `N` is the count before step 1 again.

## 6. An injected credential stays on the host

When the change touches a VM run's target credentials, the run's proxy, or the authority the guest trusts.

1. `CANARY_KEY=$(cat "$RUN/canary") H cli "$RUN" vm-secret --dir "$W" --env CANARY_KEY -- config secret set anthropic --env CANARY_KEY < /dev/null`, which reads standard input to refuse a value given there, so it waits while standard input stays open; then `H cli "$RUN" vm-target --dir "$W" -- config target set key --harness claude-code --login api-key --secret anthropic`.
2. `guest.sh` is, with `PORT` written out:

   ```sh
   printenv ANTHROPIC_API_KEY
   curl -sS -o /dev/null -w '%{http_code}\n' -H "x-api-key: $ANTHROPIC_API_KEY" http://host.pandra.internal:PORT/mcp
   curl -sSv -o /dev/null https://api.anthropic.com/ 2>&1 | grep -i 'issuer:'
   curl -sSv -o /dev/null https://example.com/ 2>&1 | grep -i 'issuer:'
   env -u SSL_CERT_FILE -u CURL_CA_BUNDLE curl -sS -o /dev/null -w '%{http_code}\n' https://api.anthropic.com/
   ```

   `CANARY_KEY=$(cat "$RUN/canary") H cli "$RUN" vm-inject --dir "$W" --env CANARY_KEY -- run . --backend vm --headless --target key --allow-host localhost:PORT --allow-host example.com --prompt hi` prints `VERIFY-PANDRA-OK`.
3. `guest.txt` has, in order: a line that starts with `pandra-ph-`, the guest's variable; a status code from the MCP server; an `issuer:` line that names `Pandra run CA`, for `api.anthropic.com`; an `issuer:` line that names a public authority, for `example.com`; and a status code with no certificate error, since the guest's system store trusts the run's authority. `grep -c CANARY-KEY-5b1d "$W/.fake/guest.txt"` prints `0`.
4. The last request in `$RUN/servers/requests.jsonl` from the MCP server has `expected_header` `no match`, and no request has `match`: only the key itself, sent from the guest, would match, so the guest held the placeholder and the run's proxy left a request to another host as it was.

## 6a. A host variable passed with `--env`

When the change touches `--env` or the environment variables a guest's harness gets.

1. `guest.sh` is `printf '%s\n' "${PASSED-unset}" "${WRITTEN-unset}" "${MISSING-unset}"`. `PASSED=host-4b1e H cli "$RUN" vm-env --dir "$W" --env PASSED -- run . --backend vm --headless --env PASSED --env WRITTEN=w-7d2c --env MISSING --prompt hi` prints `VERIFY-PANDRA-OK`, and `guest.txt` is `host-4b1e`, `w-7d2c`, and `unset`: `NAME` alone took the host's value, and a name the host does not set was not passed.
2. `PASSED=host-4b1e H cli "$RUN" vm-env-dry --dir "$W" --env PASSED -- run . --backend vm --dry-run --env PASSED --env WRITTEN=w-7d2c --prompt hi` lists, under `Environment variables`, `PASSED` and `WRITTEN`, each with `-` for its value and the origin `--env`. Neither `host-4b1e` nor `w-7d2c` is in its `stdout` or `stderr`, and `grep -rl -D skip -e host-4b1e -e w-7d2c "$RUN/config" "$RUN/state" "$RUN/data/pandra/sessions" "$RUN/data/pandra/run"` prints nothing and exits 1: no session or run record kept a value. The VM disks under `data/pandra/vm` are left out, since reading them takes minutes.
3. `H cli "$RUN" vm-env-host --dir "$W" -- run . --env WRITTEN=w-7d2c --prompt hi` exits 2 with `--env needs the vm backend; add --backend vm` on stderr.
4. `ID` is the first line `H cli "$RUN" vm-env-ps -- ps -a -q` prints, the session of step 1. `guest.sh` is `printf '%s\n' "${RESUMED-unset}"`. `RESUMED=r-55aa H cli "$RUN" vm-env-resume --dir "$W" --env RESUMED -- resume ID --headless --env RESUMED --prompt hi` prints `VERIFY-PANDRA-OK`, `guest.txt` is `r-55aa`, and the `grep` of step 2 with `-e r-55aa` added prints nothing and exits 1.

## 7. Git in a linked worktree in the guest

When the change touches what a VM run shares of a workspace's repository, or the guest's Git configuration.

1. `g -C "$W" worktree add -q -b feature "$RUN/work/wt"` makes a linked worktree of the project, `WT=$RUN/work/wt`, whose Git directory lies in `$W/.git`, a second share. `mkdir -p "$WT/.fake"`, copy [claude-vm-guest-command.json](../scenarios/claude-vm-guest-command.json) to `$WT/.fake/claude.scenario.json`, and point the fake harness at it: `H cli "$RUN" vm-wt-env --dir "$WT" -- config set defaults.env.FAKE_HARNESS_DIR "$RUNC/work/wt/.fake"`.
2. `$WT/.fake/guest.sh` is:

   ```sh
   cd "$FAKE_HARNESS_DIR/.." || exit
   git status --short; echo "status=$?"
   echo note > note.txt && git add note.txt; echo "add=$?"
   git -c user.name=Verify -c user.email=verify@example.test commit -qm "from the guest"; echo "commit=$?"
   git config --system --get-all safe.directory
   ```

   `H cli "$RUN" vm-wt --dir "$WT" -- run . --backend vm --headless --prompt hi` prints `VERIFY-PANDRA-OK`.
3. `$WT/.fake/guest.txt` has `status=0`, `add=0`, and `commit=0`, and the two `safe.directory` lines `$RUNC/work/wt` and `$RUNC/work/app/.git`: the guest sees each share's root as root's, and Git accepts the worktree and its Git directory only because Pandra names both. On the host, `g -C "$W" log --oneline -1 feature` shows `from the guest`.
4. `H cli "$RUN" vm-wt-env-back --dir "$W" -- config set defaults.env.FAKE_HARNESS_DIR "$RUNC/work/app/.fake"` points the fake harness back at the project.

## 8. The TUI in a VM

When the change touches a TUI run on the VM backend: the terminal the guest's harness gets through SSH, the signals it receives, or how such a run ends.

1. `F=$W/.fake`. `$F/claude.scenario.json` is [claude-tui-wait-transcript.json](../scenarios/claude-tui-wait-transcript.json) with the `version` `2.1.285 (Claude Code)` and one step added after its `EmitRaw`, `{"WriteFile": {"path": "${env:FAKE_HARNESS_DIR}/tui.ready", "contents": "ready\n"}}`, written through a quoted heredoc so the shell leaves `${...}` alone: the harness in the guest leaves `$F/tui.ready` once it shows its line, and it catches SIGINT and SIGTERM from its start. `ready() { [ -f "$F/tui.ready" ] && grep -q '"PANDRA_GUEST":"1"' "$F/claude.record.jsonl" 2>/dev/null; }` is the readiness of the run in the guest: the marker, and a start recorded with `PANDRA_GUEST=1`. Before each run below, `rm -f "$F/tui.ready" "$F/claude.record.jsonl"`, so the readiness it sees is that run's own. Take `N`, and record `H cli "$RUN" before -- ps -a -q`.
2. Ctrl-C reaches the harness in the guest: `(i=0; until ready || [ $i -ge 120 ]; do sleep 1; i=$((i+1)); done; if ! ready; then touch "$RUN/tui-ctrl-c.not-ready"; for s in $(H cli "$RUN" live -- ps -q 2>/dev/null); do H cli "$RUN" give-up -- session stop "$s" >/dev/null 2>&1; done; exit 1; fi; printf '\003'; i=0; while [ -n "$(H cli "$RUN" live -- ps -q 2>/dev/null)" ] && [ $i -lt 60 ]; do sleep 1; i=$((i+1)); done; if [ -n "$(H cli "$RUN" live -- ps -q 2>/dev/null)" ]; then touch "$RUN/tui-ctrl-c.alive"; for s in $(H cli "$RUN" live -- ps -q 2>/dev/null); do H cli "$RUN" give-up -- session stop "$s" >/dev/null 2>&1; done; fi) | H cli "$RUN" tui-ctrl-c --dir "$W" --pty -- run . --backend vm --tui`: the input waits for the harness's readiness in the guest, sends Ctrl-C, and stays open until the run ended. When readiness is not seen within 120 s, it sends nothing to the terminal, leaves `$RUN/tui-ctrl-c.not-ready`, and stops the run, and the step fails. When the run is still alive 60 s after the Ctrl-C, it leaves `$RUN/tui-ctrl-c.alive` and stops the run, so the command ends, and the step fails. Expected: neither `$RUN/tui-ctrl-c.not-ready` nor `$RUN/tui-ctrl-c.alive`; the `terminal` file shows `FAKE-TUI: waiting for a signal` and has no `interrupted` line and no `refused` line, since the guest's terminal login looks up no name the rules refuse, and the command ends within 60 s of the Ctrl-C; `H cli "$RUN" after -- ps -a` shows one session more than `before`, whose last run is `completed`, since the harness exits 0 on SIGINT. A Ctrl-C that stayed on the host would leave the run to Pandra's signal handling, which shows `interrupted`. The helper's own exit code is its shell's, so the outcome is read from `ps`.
3. A stop: after the `rm -f` above, `tail -f /dev/null | H cli "$RUN" tui-stop --dir "$W" --pty -- run . --backend vm --tui &`, with the PID of its `pandra` process kept (`pgrep -n -f '^pandra run \. --backend vm --tui$'`). Wait until `ready` holds and `H cli "$RUN" live -- ps -q` prints the run's session `ID`, at most 120 s. When either is not seen by then, the step fails: send no stop through Pandra, end the kept PID with `kill -TERM`, and stop the `tail`. Then `H cli "$RUN" stop -- session stop ID` exits 0. Expected: the kept PID is gone within 15 s (`kill -0` fails), the `terminal` file of `tui-stop` has no `refused` line, `H cli "$RUN" stopped -- ps -a` shows `ID`'s last run `interrupted`, and `N` is the count before step 2. Stop the `tail` by its PID.

## 9. A package MCP server in a VM

When the change touches how a VM run starts the MCP servers of a package, or which runner the guest gets.

1. Add the npm server `memory` to `$W/pandra.toml`, and a `[runners]` entry that no host has, so a run that read it would fail:

   ```toml
   [mcp-servers.memory]
   package = "npm"
   name = "@modelcontextprotocol/server-memory"
   version = "2.2.2"
   ```

   `H cli "$RUN" vm-mcp-runner --dir "$W" -- config set runners.npx /nonexistent` sets the entry. Copy [claude-vm-mcp-package.json](../scenarios/claude-vm-mcp-package.json) to `$W/.fake/claude.scenario.json`.
2. `H cli "$RUN" vm-mcp --dir "$W" -- run . --backend vm --headless --prompt hi` prints `VERIFY-PANDRA-OK`, and its stderr has no `did not connect` line. `$W/.fake/claude.mcp-config.json`, the MCP configuration the guest's harness got, names `"command": "npx"`: the guest started the server with its own `npx`, which exited 0, and the run read neither `[runners]` nor the host's `PATH`, where the sandbox has no `npx`.
3. `H cli "$RUN" vm-mcp-runner-back --dir "$W" -- config unset runners.npx` removes the entry, and `g -C "$W" checkout -- pandra.toml pandra.lock` removes the server.

## 9a. A development build finds its guest beside it

When the change touches which guest a VM run uses, or `cargo xtask build-vm`. It runs before journey 10, so a run needs no `--harness`. The sandbox's `bin/pandra` and `G` are both built without `PANDRA_BUILD_COMMIT` and from the same version, so `G` is a guest of the sandbox's build.

1. Copy [claude-answer.json](../scenarios/claude-answer.json) to `$W/.fake/claude.scenario.json`. `H cli "$RUN" vm-beside-unset -- config unset vm.guest` prints `unset vm.guest`. `{ cat "$G"; printf beside; } > "$RUN/bin/pandra-guest"` puts a guest beside the sandbox's `pandra` whose key, the key of a local guest `B=$( { printf pandra-local-guest:; cat "$RUN/bin/pandra-guest"; } | shasum -a 256 | cut -c1-64)`, differs from `G`'s, which the earlier journeys used; the bytes after the executable change nothing in how it runs.
2. `H cli "$RUN" vm-beside --dir "$W" -- run . --backend vm --headless --prompt hi` prints `VERIFY-PANDRA-OK`, and `ls "$RUN/data/pandra/vm/guest"` lists `$B`: the run booted the guest beside the binary, not a downloaded or configured one.
3. `cp "$RUN/bin/pandra" "$RUN/bin/pandra-guest"` puts the macOS build there, which holds the same marker but is not a Linux executable. Record `H cli "$RUN" vm-other-ps0 -- ps -a -q`. `H cli "$RUN" vm-other --dir "$W" -- run . --backend vm --headless --prompt hi` exits 1, and its stderr has `beside $RUN/bin/pandra; build one with ` followed by `` `cargo xtask build-vm` in `` and `$RUN/bin/pandra-guest is another build`, each path written out. `H cli "$RUN" vm-other-ps1 -- ps -a -q` prints what `vm-other-ps0` printed: the refusal made no session. Then `rm "$RUN/bin/pandra-guest"`.
4. From the checkout's root, `CARGO_TARGET_DIR="$RUN/bvm" cargo xtask build-vm` and then `CARGO_TARGET_DIR="$RUN/bvm" cargo xtask build-vm --release` each exit 0, and their last lines are `build-vm: built $RUN/bvm/PROFILE/pandra and its guest $RUN/bvm/aarch64-unknown-linux-musl/PROFILE/pandra` with `PROFILE` `debug` and `release`. `H cli` runs only `bin/pandra`, so the next step starts these builds itself with the environment `H cli` gives.
5. For each `PROFILE`, `mkdir -p "$RUN/dev-PROFILE"`, `ln -s "$RUN/bvm/PROFILE/pandra" "$RUN/dev-PROFILE/pandra"`, then, in `$W`, `env -i HOME="$RUN/home" XDG_CONFIG_HOME="$RUN/config" XDG_DATA_HOME="$RUN/data" XDG_STATE_HOME="$RUN/state" XDG_CACHE_HOME="$RUN/cache" PATH="$RUN/bin:/usr/bin:/bin" TERM="$TERM" SSL_CERT_FILE="$CA_FILE" "$RUN/dev-PROFILE/pandra" run . --backend vm --headless --prompt hi > "$RUN/evidence/dev-PROFILE.out" 2> "$RUN/evidence/dev-PROFILE.err"` exits 0 with `VERIFY-PANDRA-OK` on stdout, and `ls "$RUN/data/pandra/vm/guest"` lists the key of `$RUN/bvm/aarch64-unknown-linux-musl/PROFILE/pandra`, computed as `B` is: the binary started through a link found the guest Cargo built in its own target directory and profile.
6. A build that takes its guest from its release never looks beside itself. From the checkout's root, `PANDRA_GUEST_SOURCE=release CARGO_TARGET_DIR="$RUN/bvm" cargo xtask build-vm` exits 0, so a guest of the same commit lies where a build without the variable would look. Take `V` from the `version` line of `Cargo.toml`, and record `ls "$RUN/data/pandra/vm/guest"`. In `$W`, run the command of step 5 with `"$RUN/dev-debug/pandra"`, its output in `$RUN/evidence/dev-from-release.out` and `.err`. When `git rev-parse HEAD` prints the commit of the published tag `v$V` (`git ls-remote https://github.com/pandra-io/pandra "refs/tags/v$V^{}"`), it exits 0 with `VERIFY-PANDRA-OK`, and `vm/guest` lists one entry more. Otherwise it exits 1, its stderr holds `https://github.com/pandra-io/pandra/releases/download/v$V/`, followed by `sha256.sum` and `the server answered with HTTP status 404` while `v$V` is not published, or by `is another build` once it is, and `vm/guest` lists what it listed before. Either way the run did not use the guest beside the build, which would boot.
7. `H cli "$RUN" vm-beside-back -- config set vm.guest "$G"` prints `set vm.guest = "<G>"`, so journey 10 runs with the configured guest.

## 10. Codex's commands reach the network in a VM, not on the host

When the change touches the permission settings a Codex run opens its thread with, in a VM or on the host. It runs last: once Codex is installed beside Claude Code, a run must name its harness or target.

1. Copy [codex-answer.json](../scenarios/codex-answer.json) to `$W/.fake/codex.scenario.json`. `D=$RUN/data/pandra/harnesses/codex`: the Linux fake harness of the setup's step 1, `$T/aarch64-unknown-linux-musl/release/pandra-fake-harness` (journeys 1a and 8 reuse the name `F`), is copied to `$D/0.167.2-linux-arm64/bin/codex`, the Codex the guest runs, and the sandbox's fake harness, `cp -L "$RUN/bin/claude"`, to `$D/0.167.2/bin/codex`, the one a host run starts; `$RUN/config/pandra/config.toml` gains `[harnesses.codex]` with `version = "0.167.2"`. `CK=dummy-openai-3e1f H cli "$RUN" vm-codex-secret --dir "$W" --env CK -- config secret set openai --env CK < /dev/null`, then `H cli "$RUN" vm-codex-target --dir "$W" -- config target set ck --harness codex --login api-key --secret openai`.
2. `CK=dummy-openai-3e1f H cli "$RUN" vm-codex --dir "$W" --env CK -- run . --backend vm --headless --target ck --prompt hi`, whose secret reads `CK` when the run starts, prints `VERIFY-PANDRA-OK`. The record keeps each line Pandra wrote as escaped JSON in its `line` field, so `grep thread/start "$W/.fake/codex.record.jsonl"` prints one line that holds `\"sandbox\":\"workspace-write\"` and, in its `config`, `sandbox_workspace_write.network_access\":true`.
3. `rm "$W/.fake/codex.record.jsonl"`, then `CK=dummy-openai-3e1f H cli "$RUN" host-codex --dir "$W" --env CK -- run . --headless --target ck --prompt hi` prints `VERIFY-PANDRA-OK`, and its `thread/start` line holds `\"sandbox\":\"workspace-write\"` and no `network_access`: on the host, Codex's sandbox keeps its commands off the network.

Then `H cleanup "$RUN"`.
