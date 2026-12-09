# Verification journey of the console

A journey through the console, which `pandra` without a subcommand opens on a terminal: when the change touches `crates/pandra-console`, `pandra` without a subcommand, or `crates/pandra-cli/src/console.rs`. It runs on the sandbox of [the skill](../SKILL.md), with the fake harness. `crates/pandra-console/src/app/tests.rs`, `jobs/tests.rs`, `mouse/tests.rs`, `widgets/question/tests.rs`, and the screens' tests own the console's rules on ratatui's test backend, and `crates/pandra-cli/tests/it/console.rs` owns opening it, its signals, its mouse reporting, and handing over the terminal on a pseudo-terminal; this journey drives the built binary on a pseudo-terminal under `script`, with its servers and keychain.

The console shows six panels down the left, `[0] Settings` to `[5] Secrets`, the focused one in heavy lines (`┏`), the focus on `[2] Agents` when it opens, a main pane on the right with the selected item, such as an agent's pane titled `Agent`, which has no tabs, or a session's tabs `Details - Log`, and a bottom line with the keys. Questions, forms, and confirmations open as pop-ups in the middle. `0` to `5` focus a panel, Enter on a panel's row focuses the main pane, Escape goes back, and `?` opens the keys pop-up.

Every step under `--pty` gets a label of its own, `L=NAME-$(date +%s%N)`, and `--cols 100`, since the console draws nothing below 60 columns; the terminal has 24 rows. The console redraws only the cells that changed, so a phrase can reach the `terminal` file in pieces, and an earlier frame's text stays in it: each key waits for its text on the screen as a terminal emulator shows it, replayed with pyte, through these functions, defined after `RUN` and before each step:

```sh
cat > "$RUN/seen.py" <<'EOF'
import copy, os, sys, pyte

class Screen(pyte.Screen):
    """Keeps the main screen apart from the alternate one, as a terminal does."""
    def set_mode(self, *modes, **kwargs):
        if kwargs.get("private") and 1049 in modes:
            self.main = (copy.deepcopy(self.buffer), copy.copy(self.cursor))
            self.erase_in_display(2)
        super().set_mode(*modes, **kwargs)
    def reset_mode(self, *modes, **kwargs):
        if kwargs.get("private") and 1049 in modes and hasattr(self, "main"):
            self.buffer, self.cursor = self.main
            self.dirty.update(range(self.lines))
        super().reset_mode(*modes, **kwargs)

data = open(sys.argv[1], 'rb').read().split(b'\n', 1)[-1]
screen = Screen(int(os.environ.get('COLS', '100')), 24)
pyte.ByteStream(screen).feed(data)
sys.exit(0 if any(sys.argv[2] in line for line in screen.display) else 1)
EOF
term() { echo "$(find "$RUN/evidence" -maxdepth 1 -name "*-$L")/terminal"; }
ask() { for i in $(seq 150); do [ -f "$(term)" ] && uv run -q --no-project --with pyte python "$RUN/seen.py" "$(term)" "$1" && return; sleep 0.2; done; echo "never shown: $1" >&2; return 1; }
back() { for i in $(seq 150); do [ "$(grep -ao $'\x1b\\[?1049h' "$(term)" | wc -l)" -ge "$1" ] && return; sleep 0.2; done; echo "never back: $1" >&2; return 1; }
bye() { sleep 5; for i in 1 2 3 4 5; do printf '\x03'; sleep 0.5; done; sleep 2; }
click() { printf '\x1b[<0;%s;%sM\x1b[<0;%s;%sm' "$1" "$2" "$1" "$2"; }
cells() { uv run -q --no-project --with pyte python -I "$RUN/cells.py" "$@"; }
cat > "$RUN/cells.py" <<'EOF2'
import json, os, re, sys

def main():
    import pyte
    mode, path, text = sys.argv[1], sys.argv[2], sys.argv[3]
    # From script's header to where the console first turns mouse reporting off, as it hands the
    # terminal to a command or exits, so that script's trailer does not scroll the last frame.
    data = open(path, 'rb').read().split(b'\n', 1)[-1].split(b'\x1b[?1000l', 1)[0]
    screen = pyte.Screen(int(os.environ.get('COLS', '100')), 24)
    stream = pyte.ByteStream(screen)
    if mode == 'cell':
        # The last frame the console drew: the first row holding TEXT, the cell under its first
        # character, and how many cells from there are underlined.
        stream.feed(data)
        for y in range(screen.lines):
            line = ''.join(screen.buffer[y][x].data for x in range(screen.columns))
            x = line.find(text)
            if x >= 0:
                cell = screen.buffer[y][x]
                run = 0
                while x + run < screen.columns and screen.buffer[y][x + run].underscore:
                    run += 1
                print(json.dumps({'row': y + 1, 'fg': cell.fg, 'bg': cell.bg, 'bold': cell.bold, 'underlined': run}))
                return 0
        return 1
    if mode == 'first':
        pattern = re.compile(text)
    elif mode != 'ever':
        return 2
    # The frames, split where the console hides or shows the cursor after each draw: a frame that
    # shows it ends with `?25h` and no `?25l`.
    for part in re.split(rb'(?=\x1b\[\?25[lh])', data):
        stream.feed(part)
        shown = '\n'.join(screen.display)
        if mode == 'ever':
            # TEXT is a literal here, never a pattern.
            if text in shown:
                return 0
            continue
        numbers = [int(n) for n in pattern.findall(shown)]
        if numbers:
            print(max(numbers))
            return 0
    return 1

try:
    sys.exit(main())
except Exception as error:
    # Exit 2, never 1, so a failed replay never reads as text that was never shown.
    print(f'cells.py: {error}', file=sys.stderr)
    sys.exit(2)
EOF2
```

`ask TEXT` waits until one row of the screen shows `TEXT`, so it waits for a phrase that does not wrap; `back N` waits until the console has entered the alternate screen `N` times, so a key typed after a handed command reaches the console again; `bye`, which ends every step's keys, closes a console that an earlier `ask` left open, as Ctrl-C does outside a question, so a step that misses its text ends instead of waiting. `click X Y` types a press and a release of the left button at column `X` and row `Y`, counted from 1, as a terminal sends them in SGR mode; the wheel is `\x1b[<64;X;YM` up and `\x1b[<65;X;YM` down. `printf '\r'` is Enter, `printf '\x1b[B'` Down, `printf '\x1b'` Escape, `printf '\t'` Tab, `printf '\x1b[Z'` Shift-Tab, and `printf '\x03'` Ctrl-C. A step under `--cols N` other than 100 sets `COLS=N` for its `ask` and its `cells`.

`cells MODE FILE TEXT` reads a step's `terminal`, or a copy of it, up to where the console first turns mouse reporting off, as it hands the terminal to a command or exits, so that `script`'s trailer does not scroll the last frame; use it only in a step whose keys hand the terminal to no command, since it reads no frame after the first hand-over. `cells cell` prints the row, the colors, bold, and the underline of the cell where TEXT starts in the last frame, as JSON; `cells ever` exits 0 when any frame showed TEXT, read as a literal; and `cells first` prints the largest number the pattern TEXT captures in the first frame where it matches. Each exits 1 when nothing matched and 2 when the replay itself failed, so a step that expects 1 fails on an error. Inside a step's keys, a `cells` call sends its output to a file, never to the console, which reads the keys from the same stream. pyte gives the followed row's dark blue background as `005f87`, green as `00cd00`, and the blue of a selected row as `0000ee`. A replay of a whole step reads its `terminal` from the second line, `uv run -q --no-project --with pyte python` with `seen.py`'s `Screen`, which keeps the main screen apart from the alternate one.

`A` is the project of [servers.md](servers.md) journey 4, made the same way in each run directory that needs it:

```sh
H servers "$RUN" --mcp-registry --oci anonymous && . "$RUN/servers/servers.env"
mkdir -p "$RUN/work/a"
H cli "$RUN" init-a --dir "$RUN/work/a" -- init --name notifier
printf '\n[mcp-servers.slack]\nregistry = "com.slack/slack-mcp"\nregistry-url = "%s"\n\n[env.SLACK_CHANNEL]\ndescription = "channel to post to"\n' "$MCP_REGISTRY_URL" >> "$RUN/work/a/pandra.toml"
H cli "$RUN" add-a --dir "$RUN/work/a" -- add --mcp com.slack/slack-mcp
```

## 1. Opening and closing

1. `H cli "$RUN" alone --` (no arguments, without `--pty`) exits 2 with `error: a subcommand is required` on `stderr`; the `find` listings of `config/`, `data/`, `state/`, and `cache/` taken before and after are equal.
2. With `A` made and `L=open-$(date +%s%N)`, `(ask '[5] Secrets' && ask '? keys · q quit' && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0, its `q` typed once the panels and the bottom line show, so no `never shown` line is printed. The screen shows the six panels `[0] Settings` to `[5] Secrets`, the focused `┏[2] Agents` third, the local project's row first in it, `. (a)`, the last segment of its directory, with its state, and the main pane titled `Agent` with the project's parts, whose first row reads `Status` and `not ready: 2 missing: tenant-id, token`, a value that may wrap onto the rows under it; the bottom line ends with `? keys · q quit`. The `terminal` holds `\x1b[?1049h` and `\x1b[?1000h`, and `\x1b[?1000l` and `\x1b[?1049l` after the last frame.

## 2. An MCP configuration from a server's row

In a run directory with `A` and no configuration file:

```sh
L=mcp-$(date +%s%N)
( ask '. (a)' && printf '\r' && ask '┏Agent' && printf 'jjj\r' \
  && ask '+ New MCP configuration' && printf '\r' \
  && ask 'Value' && printf 'T0123\r' && ask '+ New secret' && printf '\r' \
  && ask 'Secret name' && printf '\x15tok3\r' && ask 'Give its source' && printf '\r' \
  && ask 'Where is the value?' && printf '\x1b[B\x1b[B\x1b[B\x1b[B\r' \
  && ask 'Environment variable (e.g.' && printf 'TOK3\r' && ask 'tok3  (new)' && printf '\r' \
  && ask 'Send the value as it is' && printf '\r' && ask 'a-slack  (new)' && printf '\r' && ask 'would receive' \
  && for i in $(seq 30); do printf '\x1b[B'; sleep 0.1; done && ask 'Allow it?' && ask 'tenant-id=T0123' \
  && ask "○ Allow    ● Don't allow" && printf 'y' && ask "● Allow    ○ Don't allow" && printf '\r' \
  && ask 'Notice' && printf '\r' && ask 'allowed' && printf 'q'; bye ) \
  | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --
```

Enter on the local project's row focuses the agent's pane: `Status` and `not ready: 2 missing: tenant-id, token`, `Approval -`, `Target none`, `! MCP server slack`, its `Configuration none`, `!   tenant-id not set`, `!   token not set`, and `SLACK_CHANNEL not set (optional)`. Down three times and Enter on `MCP server slack` opens the pop-up `MCP server slack` in the middle, whose first row is the question `◆ Configuration`, without `?` and not its title again, and whose only choice is on the row under it, in the gutter: `│ › 1. + New MCP configuration`, then the trail's end, `└`. Enter on it opens the pop-up `New MCP configuration`, which asks `tenant-id`'s value under the header rows `For  MCP server slack` and `Input  tenant-id  Slack workspace ID · required` and a rule, then `◆ Value  required`, its mark dim, over its field, `│ › `, with no `◇` row of the picker above it. The secret picker's only row is `+ New secret`. The form's `Secret name` field starts with the name it proposes, `a-slack-token`, which Ctrl-U (`\x15`) clears before `tok3`. `How do you want to provide it?` has `Give its source` as its only row, since the sandbox has no keychain; `Where is the value?` lists the sources from `1Password reference`, four Downs reaching `Environment variable`, and the variable's question reads `Environment variable (e.g. ANTHROPIC_API_KEY)`. The new secret's form is titled `New secret`, with `For  New MCP configuration` and the `token` input's row in its header; once it is done the secret picker comes back with `tok3  (new)` selected, which Enter takes. Once the configuration's form is done, the pop-up `MCP server slack` comes back with `a-slack  (new)` selected, which Enter takes. The allowance pop-up shows `MCP server "slack" of` the project's directory and `would receive:`, then its rows without colons, each value in one column: `Server    com.slack/slack-mcp 2.0.0`, `Registry  MCP Registry, 127.0.0.1:` followed by the fake registry's port, `URL       https://mcp.slack.com/mcp`, `Inputs    tenant-id  <- "T0123"`, and under it `token      <- secret tok3 (env TOK3)`, then `Changes to` and the configuration file's path, with the rows `Secret tok3 (new)` and `+ store  env TOK3`, `MCP configuration a-slack (new)` with `+ tenant-id  "T0123"` and `+ token      secret tok3`, and `Agent` with the project's directory and `+ MCP server slack  uses a-slack, allowed`, then `The same change from a shell` with `pandra config secret set tok3 --env TOK3` and `pandra config mcp set a-slack --agent . --server slack --secret token=tok3 --value tenant-id=T0123`. `◆ Allow it?` stands under a rule at the pop-up's bottom, with `│ ○ Allow    ● Don't allow` on the row under it and `└` under that, and stays there while Down scrolls the rows above it until the command's last row, `--value tenant-id=T0123`, shows. `y` moves `●` to `Allow` and saves nothing, so the pop-up stays; after Enter, the `Notice` pop-up shows `Saved` and `TOK3 is not set here; the secret can be read where it is`. The step exits 0, and `H cli "$RUN" show --dir "$RUN/work/a" -- config show --agent .` shows `Allowed:        yes` and ends `Complete.`

## 3. A target with a typed secret

In a new run directory with `A`, after `H keyring "$RUN"`, the keys up to the save pop-up are:

```sh
keys() { ask '. (a)' && printf '\r' && ask '┏Agent' && printf 'jj\r' \
  && ask '+ New target' && printf '\r' && ask 'Which harness does it use?' && ask 'codex' && printf '\r' \
  && ask 'anthropic subscription' && printf '\x1b[B\r' && ask 'Type or paste the value' && printf '\r' \
  && ask 'hidden' && printf 'dummy-key-2\r' \
  && ask '◆ Model' && printf '\r' && ask '◆ Effort' && printf '\r' && ask '◆ Target name' && printf '\r' \
  && ask '◆ Secret name' && printf '\x15work-key\r' && ask 'same change from a shell'; }
```

1. With the `find` listing of `config/` and `data/` taken after `H cli "$RUN" ls -- agent list`, which makes the store's empty directories as the console's Agents panel does, and `L=target-$(date +%s%N)`, `(keys && for i in $(seq 30); do printf '\x1b[B'; sleep 0.1; done && ask 'pandra config target use claude-code --agent .' && printf '\x1b' && ask '+ New target' && printf '\x1b' && ask 'SLACK_CHANNEL' && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0. Enter on the `Target none` row, two rows down the agent's pane, opens the target picker pop-up `Target of . (a)`, whose question is `◆ Target` with `│ › 1. + New target` as its only row under it; `+ New target` asks the questions of a new target in `config setup`, in the pop-up `New target` with `For  Target of . (a)` in its header: the harnesses from `claude-code`, the logins from `Use the harness's own login` and then `anthropic api-key (ANTHROPIC_API_KEY)`; with the keychain, `Type or paste the value` is the first row of the secret's source, and the value is asked as `Value to store in the OS keychain (hidden)`, with no `:`; then `Model` with `claude-code's default` first, `Effort`, `Target name`, and last `Secret name`, whose field starts with the name it proposes, `claude-code-api-key`, which Ctrl-U clears before `work-key`. The save pop-up lists, under `Changes to` and the configuration file's path, the rows `Secret work-key (new)` with `+ store  OS keychain`, `Target claude-code (new)` with `+ harness  claude-code` and `+ login    api-key, secret work-key`, and `Agent` with the project's directory and `+ target  claude-code`, then `pandra config secret set work-key --keychain`, `pandra config target set claude-code --harness claude-code`, and `pandra config set --target claude-code --secret work-key env.ANTHROPIC_API_KEY`, which may wrap onto the row under it. A long run directory can make the pop-up taller than the screen, so Down scrolls it until its last row, `pandra config target use claude-code --agent .`, shows, which the step waits for. The first Escape goes back to the target picker, the second to the agent's pane. The `find` listing is the same as before, no `config.toml` exists, and after `set -a; . "$RUN/keyring/pandra.env"; set +a`, `secret-tool lookup service pandra account work-key` prints nothing and exits 1.
2. With `L=target-save-$(date +%s%N)`, `(keys && printf '\r' && ask 'SLACK_CHANNEL' && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --`, the same keys with Enter at the save pop-up, exits 0; `config.toml` holds the tables the save pop-up listed, the agent's pane shows `Target claude-code (this agent)` with its `Harness` and `Credential` rows under it, and `secret-tool lookup service pandra account work-key` prints `dummy-key-2`.
3. With `L=target-rm-$(date +%s%N)`, `( (ask '. (a)' && printf '3' && ask '┏[3] Targets' && printf 'x' && ask 'remove claude-code --force' && ask 'Target claude-code (removed)' && ask '- target' && printf '\r' && ask 'No targets.') || touch "$RUN/target-rm-failed"; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0, and `$RUN/target-rm-failed` does not exist: `x` on the Targets panel's `claude-code`, the target of `A`, opens the save pop-up, which shows the rows `Target claude-code (removed)` with `- harness  claude-code` and `- login    api-key, secret work-key`, and `Agent` with the project's directory and `- target  claude-code`, and `pandra config target remove claude-code --force` before Enter. `No targets.` is what the Targets panel shows once the save has removed its only target, which the pop-up before the save cannot show. `config.toml` then has no `[targets.claude-code]` and no `target = "claude-code"`, and keeps `[secrets.work-key]`, and `H cli "$RUN" show-a --dir "$RUN/work/a" -- config show --agent .` shows `none (Pandra picks the harness)` for the target.
4. With `L=secret-rm-$(date +%s%N)`, `( (ask '. (a)' && printf '5' && ask '┏[5] Secrets' && printf 'x' && ask 'pandra config secret remove work-key' && ask 'and its value in the OS keychain' && printf '\r' && ask 'No secrets.') || touch "$RUN/secret-rm-failed"; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0, and `$RUN/secret-rm-failed` does not exist: `x` on the Secrets panel's `work-key`, which nothing names after step 3, opens the save pop-up with the row `Secret work-key (removed)` and `and its value in the OS keychain` beside it, then `- store  OS keychain`, and `pandra config secret remove work-key`, without `--force`, before Enter. `config.toml` then has no `[secrets.work-key]`, and `secret-tool lookup service pandra account work-key` prints nothing and exits 1.
5. A variable's form: with `L=variable-$(date +%s%N)`, `(ask '. (a)' && printf '\r' && ask '┏Agent' && ask 'Add your description here' && printf 'jjjjjjjj\r' && ask 'Variable  SLACK_CHANNEL  channel to post to · optional' && ask 'How is it set?' && printf '\x1b' && ask '┏Agent' && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0 with no `never shown` line. The step waits for the package's rows, which the variable's details come from, before Enter on `SLACK_CHANNEL`, eight rows down the agent's pane; the pop-up `Variable SLACK_CHANNEL` then shows the header row `Variable  SLACK_CHANNEL  channel to post to · optional` above `◆ How is it set?`, and a header row with nothing after the name prints `never shown`.

## 4. Pulling, approving, and running

In the run directory of journey 3, with `B`, a project without MCP servers, pushed to the registry; the pulled package is a remote agent, which needs approval:

```sh
mkdir -p "$RUN/work/b"
H cli "$RUN" init-b --dir "$RUN/work/b" -- init --name plain
H cli "$RUN" push-b --dir "$RUN/work/b" -- push "$OCI_HOST/acme/plain:1.0.0"
H scenario "$RUN" .agents/skills/pandra-verify/scenarios/claude-tui-wait-transcript.json
H cli "$RUN" pull-b -- pull "$OCI_HOST/acme/plain:1.0.0"
L=run-ask-$(date +%s%N)
(ask 'Approve this agent?' && printf 'n'; sleep 5) | H cli "$RUN" "$L" --pty --cols 100 -- run "$OCI_HOST/acme/plain:1.0.0" --prompt hi
L=pull-$(date +%s%N)
( ask '[5] Secrets' && printf 'p' && ask 'Reference' && printf '%s\r' "$OCI_HOST/acme/plain:1.0.0" \
  && ask 'Approve this agent?' && printf '\r' && ask 'needs approval' && printf 'p' && ask 'Reference' \
  && printf '%s\r' "$OCI_HOST/acme/plain:1.0.0" && ask 'Approve this agent?' && printf 'y' && ask "● Approve    ○ Don't approve" && printf '\r' \
  && ask 'approved' && printf 'r' && ask 'FAKE-TUI' && printf '\x03' \
  && ask 'Press Enter to return to the console' && printf '\r' && back 2 && ask '[5] Secrets' && printf 'q'; bye ) \
  | H cli "$RUN" "$L" --pty --cols 100 --
```

`pull-b` exits 0 and shows `Needs approval:` with the `pandra agent trust` step. The run asked on the terminal exits 130 with `error: nothing was approved`, after the summary from `  Source:                $OCI_HOST/acme/plain` to `file its hooks run.`: `pull` asks nothing, so the run's question is the one the console's approval pop-up is compared with. The console's step exits 0. `p` opens the `Pull` pop-up, the question `◆ Reference  required` with the field, `│ ›`, under it, and `└` under the field. The `Approval` pop-up shows the same rows without their colons, each value in one column and a long one going on under it: `Source        $OCI_HOST/acme/plain`, `Digest        sha256:` with the rest of the digest on the next row, `Description   Add your description here`, and `Runs on       the host as you; --backend vm runs it in a VM`, then the note on what the approval covers as one paragraph wrapped to the pop-up's width, and `To approve it from a shell:` with `pandra agent trust $OCI_HOST/acme/plain@sha256:...`; under a rule at the pop-up's bottom, the question `◆ Approve this agent?` with `│ ○ Approve    ● Don't approve` and `└` under it. The first Enter approves nothing: the Agents panel shows the row with `needs approval`, and the second `p` meets the question again; `y` moves `●` to `Approve` and approves nothing yet, and after Enter, the agent's row reads `ready` and its pane `Approval  approved`. That row reads `plain`, the agent's short name, and `ready`, and is the panel's only one, with `1 of 1` on its lower border: the panel shows the one installed reference of the identity, which the run and both pulls kept. `r` shows `pandra run $OCI_HOST/acme/plain:1.0.0 --tui`, `FAKE-TUI: waiting for a signal`, which waits for the SIGINT that Ctrl-C gives it, and after it `To resume this session:` with `pandra resume SESSION --tui` and `Press Enter to return to the console`, after which the console comes back. `H invocations "$RUN"` shows one TUI invocation of the fake harness, with `--session-id`, whose `cwd` is `$RUN/work`, the console's directory.

Then the setup's first question over the approved agent's pane, with the screen kept in a file named for the step once the question's last choice shows, so a step that never reaches the question has no file, and its replay fails:

```sh
L=setup-box-$(date +%s%N)
( ask 'approved' && printf '\r' && ask '┏Agent' && printf 's' && ask 'Which target runs' \
  && ask '+ New target' && cp "$(term)" "$RUN/$L.terminal" && printf 'q'; bye ) \
  | H cli "$RUN" "$L" --pty --cols 100 --
uv run -q --no-project --with pyte python -c 'import sys, pyte; s = pyte.Screen(100, 24); pyte.ByteStream(s).feed(open(sys.argv[1], "rb").read().split(b"\n", 1)[-1]); print("\n".join(l.rstrip() for l in s.display))' "$RUN/$L.terminal"
grep -c $'\x1b\\[38;5;6[;m]' "$RUN/$L.terminal"
```

The step exits 0. The replayed screen keeps the panels and the agent's pane in sight around a pop-up in the middle of the screen, 80 columns wide, titled `Set up plain`, with the agent's short name, as tall as its lines: the question `◆ Which target runs $OCI_HOST/acme/plain?`, then the numbered rows `│ › 1. Use no target (Pandra picks the harness)` and `│   2. + New target`, and `└`; the `grep -c` counts at least 1, since the question is drawn in cyan; journey 3's last step removed its target, so none is listed.

## 5. Sessions

In the same run directory:

```sh
H scenario "$RUN" .agents/skills/pandra-verify/scenarios/claude-logs-wait.json
H cli "$RUN" detach-b -- run "$OCI_HOST/acme/plain:1.0.0" --detach --prompt hi
L=sessions-$(date +%s%N)
( ask '[5] Secrets' && printf '1' && ask 'active' && printf '\r' && ask 'Workspace' && printf 'l' \
  && ask '#1 > hi' && printf '\x03' && ask 'Press Enter to return to the console' && printf '\r' \
  && back 2 && ask 'Workspace' && printf ']' && ask 'Bash: sleep 30' && printf 'x' && ask '┃ ◆ Stop the run of' \
  && printf 'y' && ask '● Yes    ○ No' && printf '\r' && ask 'Stopped session' && printf 'q'; bye ) \
  | H cli "$RUN" "$L" --pty --cols 100 --
H cli "$RUN" ps -- ps -a --json
```

The step exits 0. Enter on the active session focuses the main pane on its `Details` tab, its fields one a row, each value in one column after the labels, such as `Backend` with `host`, `State` with `active`, and `Workspace` with `$RUN/work`, and under `Runs` its run with `Outcome` and `running`; its `terminal` shows `pandra logs SESSION --follow` before the log, whose `#1 > hi` shows, and the return line after the Ctrl-C, which ends the log and not the console. `]` shows the `Log` tab: a rule across the pane naming the run, `headless`, and `running`, then `#1 > hi`, `#2 Waiting for the build.`, and `#3 … Bash: sleep 30`. The stop pop-up asks `◆ Stop the run of SHORT_ID ($OCI_HOST/acme/plain, $RUN/work)?` after the border and a column of padding, a row it wraps onto going on after `│ `, with `│ ○ Yes    ● No` and `└` under it; `y` moves `●` to `Yes`, and after Enter the bottom line says `Stopped session SESSION`. `ps -a --json` shows the session's `state` `idle`. The fake harness still plays `claude-logs-wait.json`, which waits without end: a later `pandra run` in this run directory first gives it `.agents/skills/pandra-verify/scenarios/claude-answer.json` again with `H scenario`.

## 6. Without color

In the same run directory:

```sh
L=nocolor-$(date +%s%N)
( ask '[5] Secrets' && printf '3' && ask '┏[3] Targets' && printf 'n' && ask 'codex' && printf '\x1b' \
  && ask '┏[3] Targets' && printf '2\r' && ask '! MCP server slack' && printf 'q'; bye ) \
  | H cli "$RUN" "$L" --pty --cols 100 --env NO_COLOR=1 --dir "$RUN/work/a" --
grep -c $'\x1b\\[[0-9;]*3[0-9]m' "$RUN"/evidence/*-"$L"/terminal
```

The step exits 0; the `grep` counts 0 lines with a color sequence (and exits 1), the focused panel shows in heavy lines (`┏[3] Targets`), the `New target` pop-up opens over it, and the agent's pane marks the rows that block a run with `!`, `! MCP server slack` among them; the `terminal` file shows the selected row in reverse video (`\x1b[7m`) and the keys in bold (`\x1b[1m`).

## 7. A signal

In the same run directory, the console started in the background, its keys fed until a form's pop-up is open, and its process found below the `H cli` the step started:

```sh
L=signal-$(date +%s%N)
( ask '[5] Secrets' && printf '3' && ask '┏[3] Targets' && printf 'n'; sleep 30 ) | H cli "$RUN" "$L" --pty --cols 100 -- & HCLI=$!
ask 'codex'
descendants() { for c in $(pgrep -P "$1"); do echo "$c"; descendants "$c"; done; }
CONSOLE=$(for p in $(descendants "$HCLI"); do [ "$(cat /proc/$p/comm)" = pandra ] && echo "$p"; done)
kill -TERM "$CONSOLE"; wait "$HCLI"
```

The step's `exit` file holds 143, and its `terminal` file ends, before `script`'s footer, with `\x1b[?1000l`, which turns mouse reporting off, then `\x1b[?1049l` and `\x1b[?25h`. `CONSOLE` is the one `pandra` process below the kept PID.

## 8. A real harness

`real harness`, manual without the owner's login: on the owner's machine, in a scratch project with an agent pulled from `ghcr.io` as [real-harness.md](real-harness.md) names its project and login, after `pandra config target set real --harness claude-code` and `pandra config target use real`: `timeout 600 pandra`, the agent's row in the Agents panel, `r`: Claude Code's TUI takes the terminal and reads the mouse as from a shell; `/exit` returns to `Press Enter to return to the console`; Enter brings the console back on the Agents panel; `pandra logs SESSION` of the new session shows the run.

## 9. Panels, tabs, jumps, and the keys pop-up

In a new run directory with `A`, two targets, and the agent's own:

```sh
H cli "$RUN" t-work -- config target set work --harness claude-code
H cli "$RUN" t-claude -- config target set claude --harness claude-code
H cli "$RUN" t-use -- config set --agent "$RUN/work/a" target work
sha256sum "$RUN/config/pandra/config.toml" > "$RUN/before.sum"
listing() { (cd "$RUN" && find config data state cache work/a | sort); }
listing > "$RUN/before.find"; H cli "$RUN" ps-before -- ps -a -q > "$RUN/before.ps"; H invocations "$RUN" > "$RUN/before.inv"
L=panels-$(date +%s%N)
(ask '[5] Secrets' && printf '3' && ask '┏[3] Targets' && printf '\t' && ask '┏[4] MCP configurations' \
  && printf '\x1b[Z' && ask '┏[3] Targets' && printf '2' && ask '┏[2] Agents' \
  && printf '\r' && ask '┏Agent' && for i in $(seq 30); do printf 'j'; sleep 0.1; done && ask 'Environment variables' \
  && printf '1' && ask '┏[1] Sessions' && printf '2' && ask '┏[2] Agents' && ask 'Digest' \
  && printf '\r' && ask '┏Agent' && printf 'jj\r' && ask '┏Details' \
  && printf '\x1b' && ask '┏Agent' && printf '3/wo' && ask 'filter: wo' && printf '\r' && printf '\x1b' \
  && printf '2?' && ask 'Build the project again' && printf 'j' && ask 'Same as:' && ask '  pandra config setup .' \
  && printf 'jj\r' && ask 'Press Enter to return to the console' && printf '\r' && back 2 && ask '[5] Secrets' \
  && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --
sha256sum -c "$RUN/before.sum"
listing | diff "$RUN/before.find" -; H cli "$RUN" ps-after -- ps -a -q | diff "$RUN/before.ps" -
H invocations "$RUN" | diff "$RUN/before.inv" - | grep '"record":"start"' | grep -vc '"--version"'
```

Expected: exit 0 and no `never shown` line, each `ask` matching in its turn: `2`, Tab, and Shift-Tab move the heavy border; Enter focuses the agent's pane, and Down past its last part goes on under the rule through the package's rows, from `Name`, with the fields and sections `pandra agent inspect .` prints, laid out for the pane with each list item on a row of its own, until the pane scrolls to its last section, `Environment variables`; after `1` and `2` the pane still shows the package's rows, such as `Digest`, under the parts; Enter and Down twice reach the `Target` row, whose Enter focuses the main pane on `work`'s `Details`, its border heavy, the Targets panel showing `work` and the bottom line starting with `← Targets · esc back to . (a)`, and Escape comes back to the agent's pane with its border heavy; `/` types `filter: wo` on the bottom line; `?` lists the Agents panel's keys under `Agents`, from `enter` to `g`, the selected row marked `›` and no row numbered, with a box under them that describes the selected key; for `s`, the row after `enter`, the box ends its sentence with `Same as:` and names `pandra config setup .` on the row under it, two columns deeper, and Enter on `d`, two rows further, hands over `pandra run . --dry-run`, which the `terminal` shows on a line of its own; `sha256sum -c` passes, since nothing here writes the file; both `diff`s print nothing, since neither the console nor the dry run makes a file or a directory, in Pandra's directories or in the project, or a session; and the last `grep -c` counts 0 (and exits 1), since the fake harness was started only for its version.

## 10. The mouse

In the run directory of journey 9, with a session of `B`, a project without servers, and two secrets added, at 100 by 24, where the panels' column is 33 columns wide and, counted from 1, Settings takes rows 1 to 3, Sessions 4 to 7, its session at 5, Agents 8 to 10, Targets 11 to 16, as tall as its `Harnesses` tab's four rows need, its rows `claude` at 12 and `work` at 13, MCP configurations 17 to 19, and Secrets 20 to 23, `s1` at 21, once the Harnesses tab has loaded, which the keys wait for by showing it, whichever panel has the focus, and the main pane's title, while it shows the session, starts at column 35 with `Details - Log`, `Log` from column 45:

```sh
mkdir -p "$RUN/work/b"
H cli "$RUN" init-b --dir "$RUN/work/b" -- init --name plain
H cli "$RUN" run-b --dir "$RUN/work/b" -- run . --prompt hi --headless
H cli "$RUN" s1 -- config secret set s1 --env S1
H cli "$RUN" s2 -- config secret set s2 --env S2
L=mouse-$(date +%s%N)
(ask '[5] Secrets' && printf '3]' && ask 'antigravity' && printf '[2' && ask '┏[2] Agents' \
  && click 3 12 && ask '┏[3] Targets' && ask '1 of 2' \
  && click 3 13 && ask '2 of 2' && click 3 13 && ask '┏Details' \
  && click 3 5 && ask '┏[1] Sessions' && click 45 1 && ask '── run ' \
  && printf '\x1b[<65;3;21M' && ask '┏[5] Secrets' && ask '2 of 2' \
  && printf '3n' && ask 'Which harness does it use?' && click 3 9 && printf '\x1b' && ask '┏[3] Targets' \
  && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --
grep -c $'\x1b\[?1000h' "$RUN"/evidence/*-"$L"/terminal
H cli "$RUN" mouse-off -- config set console.mouse false
H cli "$RUN" mouse-show -- config show
L=mouse-off-$(date +%s%N)
(ask '[5] Secrets' && click 3 12 && printf '?' && ask 'Keys' && printf '\x1b' && ask '┏[2] Agents' \
  && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --
grep -c $'\x1b\[?1000h' "$RUN"/evidence/*-"$L"/terminal
```

Expected: both consoles exit 0 with no `never shown` line. In the first, `3` and `]` show the Harnesses tab with `antigravity`, its last row, and `[` and `2` give Agents the focus back with the Targets tab shown; then a click on Targets' first row, `claude`, focuses Targets; its second row, `work`, is selected by a click and opens on the next, the main pane's border heavy on `Details`; a click on the session's row focuses Sessions, and a click on `Log` in the main pane's title shows the session's `Log` tab, whose rule across the pane names the run, `── run ` and its short ID; the wheel down over Secrets' first row focuses Secrets and moves to `s2`; a click on the Agents panel while the `New target` pop-up asks its first question changes nothing, so Escape, which ends the walk there, leaves Targets focused. The first `grep -c` counts at least 1, and the `terminal` holds `\x1b[?1000l` after the last frame. `mouse-show`'s stdout holds `console.mouse = false` with its file and line. In the second console the click does nothing, so Agents keeps the focus, and its `grep -c` counts 0 and exits 1.

## 11. Links, Space, and the trail

In a new run directory with `A`, a target with a credential secret, a second target, and the agent's own:

```sh
H cli "$RUN" s-key -- config secret set work-key --env WORK_KEY
H cli "$RUN" t-work -- config target set work --harness claude-code --login api-key --secret work-key
H cli "$RUN" t-claude -- config target set claude --harness claude-code
H cli "$RUN" t-use -- config set --agent "$RUN/work/a" target work
sha256sum "$RUN/config/pandra/config.toml" > "$RUN/before.sum"
L=links-$(date +%s%N)
(ask '[5] Secrets' && printf '\r' && ask '┏Agent' && printf 'jj\r' && ask '┏Details' && ask '← Targets · esc back to' \
  && printf 'jjjj\r' && ask 'esc back to work' && printf '\x1b[D' && ask '┏[5] Secrets' \
  && printf '\x1b' && ask 'Credential' && printf '\x1b' && ask '┏Agent' \
  && printf '\x1b' && ask '┏[2] Agents' \
  && printf '\r' && ask '┏Agent' && printf ' ' && ask '+ New target' && printf '/cl' && ask 'filter: cl' \
  && printf '\r\r' && ask 'pandra config target use claude --agent .' && printf '\x1b' && ask '+ New target' \
  && printf '\x1b' && ask '┏Agent' \
  && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --
sha256sum -c "$RUN/before.sum"
```

Expected: exit 0 and no `never shown` line. Enter on the agent pane's `Target` row, a link, focuses the main pane on `work`'s `Details`, the Targets panel showing `work`, and the bottom line starts with `← Targets · esc back to . (a)`, the local project's short name; Enter on `work`'s `Credential` row, the fifth, focuses the main pane on `work-key`'s `Details`, the bottom line starting with `← Secrets · esc back to work`; ← goes up to the Secrets panel, its border heavy, and keeps the trail, so the bottom line still starts with `esc back to work`; Escape then comes back to `work`'s `Details` with its `Credential` row, then to the agent pane's `Target` row, then gives the focus to Agents; Escape left the pane's selection on the `Target` row, so Enter on the Agents panel focuses the pane again and Space on the `Target` row opens the target picker, whose question is `Target` and whose numbered rows are `claude` and `work` with their harness, `work` selected, and `+ New target`; `/cl` keeps `claude`, `work`, whose harness `claude-code` holds `cl`, and `+ New target`, numbered again from 1, its cursor on `claude`; choosing `claude` shows the save pop-up with `pandra config target use claude --agent .`; Escape goes back to the picker and a second Escape to the agent's pane, writing nothing, so `sha256sum -c` passes. The secret's `Details` lists `work` under `Used by` as `Target work`, with the agent on the row under it.

## 12. An agent that becomes ready

In a new run directory with `A`, journey 2's keys, with the screen kept before Enter on the server's row and after the save, and a check of the color of a text where it first shows on a kept screen, which pyte gives as `cdcd00` for yellow and `00cd00` for green:

```sh
cat > "$RUN/color.py" <<'EOF'
import sys, pyte
s = pyte.Screen(100, 24)
pyte.ByteStream(s).feed(open(sys.argv[1], 'rb').read().split(b'\n', 1)[-1])
print(next(s.buffer[y][line.find(sys.argv[2])].fg for y, line in enumerate(s.display) if sys.argv[2] in line))
EOF
L=ready-$(date +%s%N)
( ask '. (a)' && printf '\r' && ask '! MCP server slack' && cp "$(term)" "$RUN/before.terminal" && printf 'jjj\r' \
  && ask '+ New MCP configuration' && printf '\r' && ask 'Value' && printf 'T0123\r' && ask '+ New secret' && printf '\r' \
  && ask 'Secret name' && printf '\x15tok3\r' && ask 'Give its source' && printf '\r' \
  && ask 'Where is the value?' && printf '\x1b[B\x1b[B\x1b[B\x1b[B\r' \
  && ask 'Environment variable (e.g.' && printf 'TOK3\r' && ask 'tok3  (new)' && printf '\r' \
  && ask 'Send the value as it is' && printf '\r' && ask 'a-slack  (new)' && printf '\r' && ask 'would receive' \
  && for i in $(seq 30); do printf '\x1b[B'; sleep 0.1; done && ask 'Allow it?' && ask 'tenant-id=T0123' \
  && ask "○ Allow    ● Don't allow" && printf 'y' && ask "● Allow    ○ Don't allow" && printf '\r' \
  && ask 'is ready (r run)' && cp "$(term)" "$RUN/after.terminal" && printf '\r' && printf 'q'; bye ) \
  | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --
for t in before after; do uv run -q --no-project --with pyte python -c 'import sys, pyte; s = pyte.Screen(100, 24); pyte.ByteStream(s).feed(open(sys.argv[1], "rb").read().split(b"\n", 1)[-1]); print("\n".join(l.rstrip() for l in s.display))' "$RUN/$t.terminal"; done
for check in 'before 2 missing' 'before Status' 'after ready' 'after Status'; do
  uv run -q --no-project --with pyte python "$RUN/color.py" "$RUN/${check%% *}.terminal" "${check#* }"
done
```

Expected: exit 0 and no `never shown` line. Before Enter on the server's row, the Agents row of the project reads `2 missing`, in yellow; the agent pane's first row reads `Status` and `not ready: 2 missing: tenant-id, token`, the whole row yellow, and the bottom line, with that row selected, holds `enter fix`; and the `MCP server slack`, `tenant-id`, and `token` rows begin with `!`. After `y` and Enter at `Allow it?`, the bottom line reads `Saved: . (a) is ready (r run)`, the Agents row reads `ready` in green, and the first row `Status` and `ready`, in green, with no row marked. Journey 6 checks the marks without color.

## 13. A failed read in the setup walk

In a new run directory with `A` and one saved secret, so that the configuration file exists:

```sh
H cli "$RUN" s-notes -- config secret set notes-token --env NOTES_TOKEN < /dev/null
sha256sum "$RUN/config/pandra/config.toml" > "$RUN/before.sum"
L=walk-read-$(date +%s%N)
( ask '. (a)' && printf 's' && ask 'Which values does it use?' && printf '\r' \
  && ask 'Value' && printf 'T0123\r' && ask 'How do you want to provide it?' && printf '\x1b[B\r' \
  && ask 'Where is the value?' && printf '\x1b[B\x1b[B\x1b[B\r' && ask '◆ Command' && printf 'false\r' \
  && ask '`false` failed (exit 1)' && ask '│ › false' && cp "$(term)" "$RUN/refused.terminal" \
  && printf '\x1b' && ask '◆ Where is the value?' && printf 'q' \
  && ask '┏[2] Agents' && printf 'q'; bye ) \
  | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --
uv run -q --no-project --with pyte python -c 'import sys, pyte; s = pyte.Screen(100, 24); pyte.ByteStream(s).feed(open(sys.argv[1], "rb").read().split(b"\n", 1)[-1]); print("\n".join(l.rstrip() for l in s.display))' "$RUN/refused.terminal"
sha256sum -c "$RUN/before.sum"
```

Expected: exit 0 and no `never shown` line. `s` asks the setup's questions in the pop-up titled `Set up . (a)`, under a header of two rows above a rule: `MCP server` and `slack` with `com.slack/slack-mcp 2.0.0 · https://mcp.slack.com/mcp`, then the input asked about, `Input` and `token` with `Slack bot token · required · secret` at `token`'s questions. `Give its source`, `Command`, and the command `false` do not end the walk: the replayed screen shows, under the answered `◇ Where is the value?` with `│ Command` and with no answered step for the command, the same question asked again as `◆ Command that prints the value (e.g. pass show api-key)  required`, its field `│ › false` holding the command given, and under it the reason, `` `false` failed (exit 1), so secret "a-slack-token" could not be read ``, which may wrap. Escape goes back to `◆ Where is the value?`, `q` there cancels the walk and gives the focus back to the Agents panel, whose border is heavy again. The walk wrote nothing, so `sha256sum -c` passes.

## 14. Panels, screen modes, sessions, removal, the walk's pop-up, and long lists

In a new run directory with `A`, `B` a project without servers, which runs twice, and `C` a project whose remote server's `timezone` input declares 11 choices:

```sh
mkdir -p "$RUN/work/b" "$RUN/work/c"
H cli "$RUN" init-b --dir "$RUN/work/b" -- init --name plain
H cli "$RUN" run-b1 --dir "$RUN/work/b" -- run . --prompt hi --headless
H cli "$RUN" run-b2 --dir "$RUN/work/b" -- run . --prompt hi --headless
H cli "$RUN" init-c --dir "$RUN/work/c" -- init --name clock
cat >> "$RUN/work/c/pandra.toml" <<'EOF'

[mcp-servers.clock]
url = "https://clock.example/mcp"

[mcp-servers.clock.headers]
X-Timezone = "{timezone}"

[mcp-servers.clock.inputs.timezone]
description = "Your time zone"
required = true
choices = ["UTC", "Europe/London", "Europe/Berlin", "Europe/Paris", "America/New_York", "America/Chicago", "America/Los_Angeles", "Asia/Shanghai", "Asia/Tokyo", "Asia/Kolkata", "Australia/Sydney"]
EOF
H cli "$RUN" ps -- ps -a -q
```

Each `run-b` exits 0 with `VERIFY-PANDRA-OK` on its stdout, and `ps -a -q` prints two IDs. Each screen below is a copy of the `terminal` taken when its `ask` returned and before the next key, replayed with pyte as `show FILE` prints it, since a replay of the whole transcript ends on the main screen the console restores:

```sh
show() { uv run -q --no-project --with pyte python -c 'import sys, pyte; s = pyte.Screen(100, 24); pyte.ByteStream(s).feed(open(sys.argv[1], "rb").read().split(b"\n", 1)[-1]); print("\n".join(l.rstrip() for l in s.display))' "$1"; }
```

1. Six panels, then the Harnesses tab: with `L=panels-$(date +%s%N)`, `(ask '[5] Secrets' && ask '┏[2] Agents' && cp "$(term)" "$RUN/first.term" && printf '3' && ask '┏[3] Targets' && printf ']' && ask 'In use' && cp "$(term)" "$RUN/second.term" && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0 with no `never shown` line. `show "$RUN/first.term"` shows `[0] Settings` with its row whole, `target none · backend host`, `[1] Sessions` with `B`'s two sessions, each `idle`, above the focused `┏[2] Agents`, and `[3] Targets - Harnesses`, `[4] MCP configurations`, and `[5] Secrets` under it; `show "$RUN/second.term"` shows the focused `┏[3] Targets - Harnesses` listing `claude-code` with `in use`, then `codex`, `pi`, and `antigravity` with `not installed`, and the main pane's `Details` of `claude-code` with `Source   PATH` and `In use   yes`.
2. Screen modes: with `L=modes-$(date +%s%N)`, `(ask '[5] Secrets' && printf '1' && ask '┏[1] Sessions' && printf '++' && ask 'completed' && cp "$(term)" "$RUN/full.term" && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0. `show "$RUN/full.term"` has the Sessions panel across the 100 columns, each row with its short ID, `b`, the last segment of `B`'s directory, `claude-code`, `completed`, a short time such as `13s`, and `idle`; no other panel's title; and `_ zoom out` and no `+ zoom in` in the bottom line.
3. Stop and prune: with `H invocations "$RUN" > "$RUN/before.inv"` and `L=prune-$(date +%s%N)`, `(ask '[5] Secrets' && printf '1' && ask '┏[1] Sessions' && printf 'x' && ask 'is not running' && printf 'P' && ask 'Remove 2 sessions' && printf 'y' && ask '● Yes    ○ No' && printf '\r' && ask 'Removed 2 sessions' && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0: `x` on a session that is not running opens no pop-up, and the bottom line says `Session SHORT_ID is not running` at once; `P` asks `◆ Remove 2 sessions? 0 workspaces with content will be deleted with them.` in the `Prune` pop-up, with `│ ○ Yes    ● No` and `└` under it, and removes them only after `y` and Enter. `H cli "$RUN" ps-after -- ps -a -q` prints nothing, and `H invocations "$RUN" | diff "$RUN/before.inv" - | grep '"record":"start"' | grep -vc '"--version"'` counts 0 (and exits 1): the console started the fake harness only for its version, and no harness was started or stopped for a session.
4. Remove an approved agent: after `H cli "$RUN" push-b --dir "$RUN/work/b" -- push "$OCI_HOST/acme/plain:1.0.0"`, `H cli "$RUN" pull-plain -- pull "$OCI_HOST/acme/plain:1.0.0"`, and `H cli "$RUN" trust-plain -- agent trust "$OCI_HOST/acme/plain:1.0.0" --yes`, each exiting 0, `L=remove-$(date +%s%N)` and `(ask '[5] Secrets' && ask 'plain' && printf 'j' && ask '2 of 2' && printf 'x' && ask '┃ ◆ Remove ' && printf 'y' && ask '● Yes    ○ No' && printf '\r' && ask 'Removed the approval' && cp "$(term)" "$RUN/removed.term" && printf '\r' && ask '1 of 1' && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0. The `Remove` pop-up asks `◆ Remove $OCI_HOST/acme/plain:1.0.0?` after the border and a column of padding, so `ask '┃ ◆ Remove '` finds it, with `│ ○ Yes    ● No` and `└` under it; `show "$RUN/removed.term"` shows the `Notice` pop-up with `Removed $OCI_HOST/acme/plain:1.0.0 0.1.0 (package deleted)`, the version `B`'s `pandra.toml` declares, and `Removed the approval`, which Enter closes, after which the Agents panel lists only the local project (`1 of 1`); `H cli "$RUN" ls-after -- agent list -q` prints nothing.
5. The setup walk's pop-up: with `A` and no configuration file, `(cd "$RUN" && find config | sort) > "$RUN/walk.find"`, `L=walk-$(date +%s%N)`, and `(ask '[5] Secrets' && printf 's' && ask 'Which values does it use?' && printf '\r' && ask 'Value' && cp "$(term)" "$RUN/walk.term" && printf '\x03' && ask '┏[2] Agents' && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0. `show "$RUN/walk.term"` shows, in the pop-up `Set up . (a)`, the header's rows `MCP server  slack  com.slack/slack-mcp 2.0.0 · https://mcp.slack.com/mcp` and `Input       tenant-id  Slack workspace ID · required`, a rule, the answered step `◇ Which values does it use?` with `│ New values` under it, then `◆ Value  required` with its field, `│ ›`, and `└` under it, with no blank row, and `show "$RUN/walk.term" | grep -c '┃ *?'` counts 0 (and exits 1), since no line in the pop-up starts with `?`. The names `slack` and `tenant-id` are bold, and their labels dim: `uv run -q --no-project --with pyte python "$RUN/bold.py" "$RUN/walk.term" WORD`, with `bold.py` written as below, prints `True` for each, the boldness of the word's first letter in the pop-up. Ctrl-C cancels the walk, and `(cd "$RUN" && find config | sort) | diff "$RUN/walk.find" -` prints nothing.

   ```sh
   cat > "$RUN/bold.py" <<'EOF'
   import sys, pyte
   s = pyte.Screen(100, 24)
   pyte.ByteStream(s).feed(open(sys.argv[1], 'rb').read().split(b'\n', 1)[-1])
   word = sys.argv[2]
   print(next(s.buffer[y][line.find(word, line.index('┃'))].bold for y, line in enumerate(s.display) if '┃' in line and word in line[line.index('┃'):]))
   EOF
   ```

6. The registry row on the command line: `H cli "$RUN" dry --dir "$RUN/work/a" -- run . --prompt hi --dry-run` exits 1, as [servers.md](servers.md) journey 4 step 3 expects of `A` without its inputs, and `grep -A1 '^    Server:' "$(ls -d "$RUN"/evidence/*-dry)/stdout"` prints `    Server:    com.slack/slack-mcp 2.0.0` and `    Registry:  MCP Registry, ` followed by the host and port of `$MCP_REGISTRY_URL`.
7. A long list of choices in the console: with `L=narrow-$(date +%s%N)`, `(ask '[5] Secrets' && printf 's' && ask 'Which values does it use?' && printf '\r' && ask 'Choose a value:' && printf 'q' && ask '/ q' && printf '\x7ftok' && ask '/ tok' && ask 'Asia/Tokyo' && cp "$(term)" "$RUN/narrow.term" && printf '\x03' && ask '┏[2] Agents' && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/c" --` exits 0 with no `never shown` line: in the walk of `C`, `timezone`'s question is a list under the header row `Input       timezone  Your time zone · required` and `◆ Choose a value:`, whose `:` the operation writes, since only a text field's question drops it, that typing narrows and that numbers no row, where `q` is text, shown after `/`, and does not cancel; after Backspace and `tok`, `show "$RUN/narrow.term"` lists `Asia/Tokyo` alone under `/ tok`, and `uv run -q --no-project --with pyte python "$RUN/seen.py" "$RUN/narrow.term" Europe/Berlin` exits 1. Ctrl-C cancels the walk, and no `config/pandra/config.toml` exists.
8. A long list of choices on the command line: with `L=narrow-cli-$(date +%s%N)`, `(ask '> New values' && printf '\r' && ask 'enter chooses, esc goes back)' && printf 'tok' && ask 'Narrow: tok' && printf '\x1b' && ask '? Which values does it use?' && printf '\r' && ask 'Narrow:' && printf 'tok' && ask 'Narrow: tok' && ask '> Asia/Tokyo' && printf '\r' && ask 'Allow it?' && printf '\x1b' && ask '  Australia/Sydney' && ask '> Asia/Tokyo' && printf '\r' && ask 'Allow it?' && printf 'y' && ask 'Which target runs' && printf '\r' && ask 'Target: none' || printf '\x03') | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/c" -- config setup .` exits 0 with no `never shown` line. `C`'s `timezone` is asked as `? timezone: Choose a value: (type to narrow, arrows move, enter chooses, esc goes back)` over `Narrow:` and the 11 choices; Escape with `tok` typed goes back to `? Which values does it use?` instead of cancelling, and Enter there asks `timezone` again; `tok` narrows the list to `> Asia/Tokyo`; after Enter, the allowance shows `Inputs:  timezone  <- "Asia/Tokyo"` and asks `Allow it? [Y/n]`; Escape there goes back to the whole list with `Narrow:` empty and the cursor on `> Asia/Tokyo`, the earlier answer. After Enter, `y`, and Enter on `Use no target (Pandra picks the harness)`, the command prints `Allowed MCP servers: clock` and `Target: none (Pandra picks the harness)`, and `config/pandra/config.toml` holds `inputs.timezone = "Asia/Tokyo"` under `[mcp.c-clock]` and `inputs = { timezone = { value = "Asia/Tokyo" } }` under `[allowed-servers."$RUN/work/c".clock]`.
9. Copy on a real terminal (`manual`): on a Mac, in the console, `y` on a session's `Session` row in its `Details`, then Cmd-V in another terminal pastes the session's full ID; over SSH to a Linux host without a display, in iTerm2 with its clipboard access allowed, the same `y` and Cmd-V paste it too.

## 15. Fixing an agent from its summary row

In a new run directory with `A` and a saved secret whose variable the console's environment sets, so the walk reads it:

```sh
H cli "$RUN" s-tok3 -- config secret set tok3 --env TOK3 < /dev/null
L=fix-$(date +%s%N)
( ask '. (a)' && printf '\r' && ask '┏Agent' && ask 'not ready' && printf '\r' \
  && ask 'Fix . (' && ask '→ MCP server slack' && ask 'Which values does it use?' && cp "$(term)" "$RUN/fix-first.term" && printf '\r' \
  && ask 'tenant-id' && ask 'Value' && printf 'T0123\r' && ask 'How do you want to provide it?' && printf '\r' \
  && ask 'Which saved secret?' && printf '\r' && ask 'How is it sent?' && printf '\r' \
  && ask 'would receive:' && ask 'Allow it?' && cp "$(term)" "$RUN/fix-allow.term" && printf 'y' && ask '● Allow' && printf '\r' \
  && ask 'Changes to' && ask 'Allow it?' && cp "$(term)" "$RUN/fix-save.term" \
  && for i in $(seq 30); do printf '\x1b[B'; sleep 0.1; done && ask 'uses a-slack, allowed' && printf 'y' && ask '● Allow' && printf '\r' \
  && ask 'Nothing blocks it now' && cp "$(term)" "$RUN/fix-left.term" && printf '\x1b' && ask '┏Agent' \
  && printf 'q'; bye ) | H cli "$RUN" "$L" --pty --cols 100 --env TOK3=dummy-tok3 --dir "$RUN/work/a" --
H cli "$RUN" show-fix --dir "$RUN/work/a" -- config show --agent .
```

Expected: `s-tok3` exits 0; the console exits 0 with no `never shown` line. With `show` of step 14:

- `show "$RUN/fix-first.term"` has the pop-up titled `Fix . (a)`, whose first row is `→ MCP server slack  missing: tenant-id, token`, then a rule, the header's row `MCP server  slack  com.slack/slack-mcp 2.0.0 · https://mcp.slack.com/mcp`, a rule, and `◆ Which values does it use?` with `│ › 1. New values`, `│   2. Skip`, and `└` under it.
- The walk asks only `slack`'s questions of `config setup`, `tenant-id`'s `Value`, then `token`'s `How do you want to provide it?`, `Which saved secret?` with `tok3 (env TOK3)`, and `How is it sent?`, and its own `◆ Allow it?` with what the server `would receive:` in the gutter under it; `show "$RUN/fix-allow.term"` has `│ ○ Allow    ● Don't allow` under it, although `config setup` takes yes as its default there; it asks neither the target nor `SLACK_CHANNEL`.
- `show "$RUN/fix-save.term"` has the save pop-up titled `Fix . (a)` too, with the checklist's row on top, `MCP server slack  missing: tenant-id, token`, unmarked since no question is current, then a rule, what the server would receive down to `token      <- secret tok3 (env TOK3)`, and under a rule at the pop-up's bottom its own `◆ Allow it?` with `│ ○ Allow    ● Don't allow` and `└` under it; the bottom line reads `←→ select · enter confirm · esc back · ↑↓ scroll`. The run directory's path wraps the rows that name it, so how many rows under `Changes to` this first screen shows depends on the path's length. The thirty Downs scroll the rest into sight: `cells ever "$(term)" TEXT` exits 0 for each of `MCP configuration a-slack (new)`, `+ tenant-id  "T0123"`, `+ token      secret tok3`, and `+ MCP server slack  uses a-slack, allowed`, since the keys hand the terminal to no command.
- `show "$RUN/fix-left.term"` has the blockers pop-up titled `Fix . (a)`, which says `Nothing blocks it now; r runs it.`, over the agent's pane, which reads `Status` with `ready`, and the bottom line starts with `Saved: . (a)`. Escape closes it and gives the focus back to the agent's pane, whose border is heavy again.
- `show-fix` exits 0, and its stdout shows `Allowed:        yes` under `MCP server slack` and the target `none (Pandra picks the harness)`, since the fix writes no target.

## 16. A store record that cannot be used

When the change touches how a panel reads the store, its warnings, or `w`. `crates/pandra-console/src/screens/agents/tests.rs` and `used_by/tests.rs` own which warnings each panel shows; this step shows them on a terminal. In a new run directory, with the functions above defined, the project `app` built and its local name's entry rewritten as an earlier Pandra wrote it:

```sh
mkdir -p "$RUN/work/app"
H cli "$RUN" init-app --dir "$RUN/work/app" -- init --name app
H cli "$RUN" build-app --dir "$RUN/work/app" -- build
F=$RUN/data/pandra/store/names.json
jq '.names.app.bound_at = 5' "$F" > "$F.new" && mv "$F.new" "$F"
L=older-$(date +%s%N)
( ask '[2] Agents' && ask '1 warning: w shows it' && printf 'w' && ask 'pandra agent remove --force app' && printf '\r' \
  && ask 'd dry run' && printf '3' && ask '┏[3] Targets' && ask 'w show the warnings' && printf 'w' && ask 'pandra agent remove --force app' && cp "$(term)" "$RUN/older-popup.term" && printf '\r' \
  && ask 'w show the warnings' && printf 'q'; bye ) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work" --
```

Expected: the console exits 0 with no `never shown` line. The Agents panel reads `No agents.` and the Targets panel `No targets.`, each in place of a single error row, and the bottom line starts `1 warning: w shows it` while the Agents panel has the focus. The pop-up `w` opens is titled `Notice` and shows the record's path with ``the record cannot be used: invalid type: integer `5`, expected a string``, `remove the local names whose entries this version cannot use`, and `  pandra agent remove --force app`; Enter closes it. With the focus on `[3] Targets`, the bottom line offers `w show the warnings`, and the pop-up `w` opens there, kept in `older-popup.term`, gives the same step.

## 17. Readability

When the change touches how the console's lists cut, color, and name what they show, the agent's pane, a text field, the new secret's form, the save pop-up's diff, the removal of an agent, or the `Log` tab. `crates/pandra-console/src/list/tests.rs`, `widgets/question/tests.rs`, `forms/tests.rs`, `screens/agents/tests.rs`, and `screens/log/tests.rs` own these rules on ratatui's test backend; this journey shows them on a pseudo-terminal, with the functions above, `cells` among them. Each step's keys write a marker, `$RUN/ok-N`, once every `ask` before it has matched, so a step whose wait never matched fails even though `bye` closes the console with exit 0.

1. Lists at a glance. In a new run directory with `A`, at `--cols 120`:

   ```sh
   L=lists-$(date +%s%N)
   (export COLS=120; ask '. (a)' && ask 'x remove · g build again · tab next panel · ? keys' && printf '+' \
     && ask 'x remove · g build again · +/_ zoom in/out · ? keys' && printf '+' \
     && ask 'x remove · g build again · _ zoom out · ? keys' && cp "$(term)" "$RUN/full.term" && touch "$RUN/ok-1" && printf 'q'; bye) \
     | H cli "$RUN" "$L" --pty --cols 120 --dir "$RUN/work/a" --
   ```

   It exits 0 with no `never shown` line, and `$RUN/ok-1` exists. Each text holds the Agents panel's last keys, `x remove · g build again`, then the one hint that 120 columns keep before `? keys`: `tab next panel` in the normal mode, and the zoom hint in the half and the full mode, so it matches the one mode it names. `COLS=120 cells ever "$(term)" 'x remove · g build again · _ zoom out · ? keys'` exits 0, a text that only a later frame shows, which checks the helper; `COLS=120 cells ever "$(term)" '+ more'` exits 1, not 2. `COLS=120 cells cell "$RUN/full.term" '. (a)'` exits 0 and `COLS=120 cells cell "$RUN/full.term" '/work/a'` exits 1: across the screen, the Agents panel names the local project `. (a)` and never by its path, which only the agent's pane shows, on its `Identities` row.
2. One agent pane, `space change`, and a link's underline. In the same run directory, after `H cli "$RUN" t -- config target set work --harness claude-code` and `H cli "$RUN" u --dir "$RUN/work/a" -- config target use work --agent .`, with `L=pane-$(date +%s%N)`, `(ask '. (a)' && printf '\r' && ask '┏Agent' && printf 'jj' && ask 'space change' && touch "$RUN/ok-2" && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0, and `$RUN/ok-2` exists, the second `j` selecting the `Target` row. `cells ever "$(term)" 'Package'` exits 1, and the `row` that `cells cell "$(term)" 'Name'` prints is larger than the one `cells cell "$(term)" 'SLACK_CHANNEL'` prints: the package's `Name` row is in the same pane, under the parts. `cells cell "$(term)" 'work (this agent)'` prints `"underlined": 17`, the length of `work (this agent)`: an underline that ran under the blank rest of the column would count 26.
3. The followed panel's row. In the same run directory, with a session of another project: `mkdir -p "$RUN/work/b"`, `H cli "$RUN" init-b --dir "$RUN/work/b" -- init --name plain`, `H cli "$RUN" run-b --dir "$RUN/work/b" -- run . --prompt hi`, then `S=$(H cli "$RUN" ps -- ps -a -q 2>/dev/null)`. With `L=follow-$(date +%s%N)`, `(ask '. (a)' && printf '\r' && ask '┏Agent' && sleep 1 && touch "$RUN/ok-3"; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0, and `$RUN/ok-3` exists; `cells cell "$(term)" '. (a)'` prints `"bg": "005f87"` and `"bold": true`, and `cells cell "$(term)" "$S"` prints `"bg": "default"` and `"bold": false`: the followed panel's row is bold on dark blue, and the Sessions panel shows no selected row. The same keys with `--env NO_COLOR=1`, under a new `L` and with the marker `$RUN/ok-3b`, which exists afterwards, give `. (a)` `"bg": "default"` and `"bold": true`.
4. A blocker read whole. In a new run directory with `A` and no configuration file, so its agent runs on the host, with `L=blockers-$(date +%s%N)`, `(export COLS=60; ask '. (a)' && printf 'r' && ask 'These keep it from running' && ask '1. ' && ask 'which is not configured.' && touch "$RUN/ok-4" && printf '\x1b' && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 60 --dir "$RUN/work/a" --` exits 0, and `$RUN/ok-4` exists. The blockers pop-up numbers each missing input, `› 1. MCP server "slack" of . needs input "tenant-id",` and `2.`, each message wrapped whole onto the row under its first, with the selected blocker's steps, `pandra config secret set NAME --env VAR`, under the list. Then, in the same run directory, after `mkdir -p "$RUN/work/b" "$RUN/config/pandra"`, `H cli "$RUN" init-b --dir "$RUN/work/b" -- init --name plain`, and `printf '[defaults]\nbackend = "vm"\n' > "$RUN/config/pandra/config.toml"`, with `L=backend-$(date +%s%N)`, `(export COLS=80; ask '. (b)' && printf '\r' && ask 'vm (defaults.backend)' && ask 'Silicon' && { cells cell "$(term)" '…' > "$RUN/cut.json"; echo $? > "$RUN/cut.exit"; } && touch "$RUN/ok-4b" && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 80 --dir "$RUN/work/b" --` exits 0, `$RUN/ok-4b` exists, and `$RUN/cut.exit` holds `1`, which a replay error, `2`, does not. The agent's pane shows the row `Backend` with `vm (defaults.backend)`, and its `Status` wraps the `backend_unsupported` message, `the vm backend needs macOS 13 or later on Apple Silicon: ...`, so its word `Silicon` shows, which a value cut at the pane's width leaves out, and no cell of that frame holds `…`. The VM default comes last, since every agent of the run directory takes it. On a Mac with Apple Silicon and no VM guest build (`manual`), `r` on `b` lists `1. the VM guest's build is missing beside ...` whole, its last words `build-vm` on a later line.
5. A new secret asks what `config secret set` asks. In a new run directory with `A` and no keychain, with `L=secret-form-$(date +%s%N)`:

   ```sh
   ( ask '. (a)' && printf '\r' && ask '┏Agent' && printf 'jjj\r' \
     && ask '+ New MCP configuration' && printf '\r' && ask 'Value' && printf 'T0123\r' && ask '+ New secret' && printf '\r' \
     && ask 'Secret name' && ask '› a-slack-token' && printf '\r' && ask 'Give its source' && printf '\r' \
     && ask 'Where is the value?' && printf '\x1b[B\x1b[B\x1b[B\x1b[B\r' \
     && ask 'Environment variable (e.g. ANTHROPIC_API_KEY)' && printf 'TOK3\r' && ask 'a-slack-token  (new)' \
     && touch "$RUN/ok-5" && printf '\x1b\x1b\x1b' && printf 'q'; bye ) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --
   ```

   It exits 0 with no `never shown` line, and `$RUN/ok-5` exists. The form's `Secret name` field starts with the name it proposes, `a-slack-token`, which Enter takes; `Give its source` is the only way without a keychain, and four Downs from `1Password reference` reach `Environment variable`. `cells ever "$(term)" 'Use a variable'` and `cells ever "$(term)" '│ New secret'` each exit 1. No `config/pandra/config.toml` exists afterwards, since Escape saved nothing.
6. A hidden field shows `*`. In a new run directory with `A`, after `H keyring "$RUN"`, with journey 3's `keys` and this function, journey 3's keys up to the value's question:

   ```sh
   hidden() { ask '. (a)' && printf '\r' && ask '┏Agent' && printf 'jj\r' \
     && ask '+ New target' && printf '\r' && ask 'Which harness does it use?' && ask 'codex' && printf '\r' \
     && ask 'anthropic subscription' && printf '\x1b[B\r' && ask 'Type or paste the value' && printf '\r' \
     && ask 'hidden'; }
   ```

   With `L=hidden-$(date +%s%N)`, `(hidden && printf 'abcd' && ask '› ****' && touch "$RUN/ok-6" && printf '\x1b\x1b\x1b' && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0, `$RUN/ok-6` exists, since the field showed a `*` for each of the four characters, and `cells ever "$(term)" 'abcd'` exits 1.
7. The save pop-up's diff. In the run directory of step 6, with `L=diff-$(date +%s%N)`, `(keys && ask 'Secret work-key (new)' && ask 'Target claude-code (new)' && ask '+ harness' && cells cell "$(term)" '+ harness' > "$RUN/plus.json" && cells cell "$(term)" 'Target claude-code (new)' > "$RUN/heading.json" && touch "$RUN/ok-7" && printf '\x1b\x1b' && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0, and `$RUN/ok-7` exists. `$RUN/plus.json` holds `"fg": "00cd00"`, green, and `$RUN/heading.json` `"bold": true`, read while the save pop-up is drawn. No `config/pandra/config.toml` exists afterwards, since Escape saved nothing.
8. Emptying an input unsets it. In the run directory of step 5, after journey 2's keys, run as journey 2 runs them, saved `a-slack` with `tenant-id = "T0123"`: with `L=unset-$(date +%s%N)`, `(ask '. (a)' && printf '\r' && ask '┏Agent' && printf 'jjjjj\r' && ask '┏Details' && ask 'Used by' && printf '\r' && ask '› T0123' && printf '\x15\r' && ask '- tenant-id' && printf '\r' && ask '1 missing' && touch "$RUN/ok-8" && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/a" --` exits 0, and `$RUN/ok-8` exists. The five Downs reach the `tenant-id` row under `Configuration a-slack`, a link, whose Enter opens `a-slack`'s `Details` on its `tenant-id` row; its `Used by` row shows once its rows have loaded, before which an Enter finds no row, and Enter then asks the value with `T0123` in the field; Ctrl-U and Enter show the save pop-up with `- tenant-id  "T0123"`. `jq -r '.mcp_configurations[] | select(.name == "a-slack") | [.inputs[].name] | join(",")'` over the `stdout` of `H cli "$RUN" mcp-ls -- config mcp list --json` prints `token`, where it printed `tenant-id,token` before; the Agents row `. (a)` reads `1 missing`, which the agent reads only once `tenant-id` has no value.
9. The console removes an agent with its settings. In a new run directory: `mkdir -p "$RUN/work/n"`, `H cli "$RUN" init-n --dir "$RUN/work/n" -- init --name notes`, `H cli "$RUN" build --dir "$RUN/work/n" -- build`, `H cli "$RUN" t -- config target set work --harness claude-code`, and `H cli "$RUN" use -- config target use work --agent notes`. In `$RUN/work`, which holds no project, with `L=remove-settings-$(date +%s%N)`, `(ask 'notes' && printf 'x' && ask 'Remove it and its settings' && printf '\x1b[B\x1b[B\r' && ask 'Agent notes' && ask '- target' && ask 'pandra config unset agents.notes' && printf '\r' && ask 'Removed notes' && touch "$RUN/ok-9" && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work" --` exits 0, and `$RUN/ok-9` exists, the two Downs going from `Cancel` past `Remove it`; the save pop-up lists `Agent notes` with `- target  work`, then `pandra agent remove notes` and `pandra config unset agents.notes`. `H cli "$RUN" ls -- agent list -q` prints nothing, and `grep -c '^\[agents' "$RUN/config/pandra/config.toml"` prints `0`.
10. The instructions' pop-up. In a new run directory, a project `C`: `mkdir -p "$RUN/work/c"`, `H cli "$RUN" init-c --dir "$RUN/work/c" -- init --name c`, then `for i in $(seq 11); do echo "Line $i of the instructions."; done > "$RUN/work/c/instructions.md"` and `echo END-OF-TEXT >> "$RUN/work/c/instructions.md"`, 12 lines. With `L=instructions-$(date +%s%N)`:

    ```sh
    (ask '. (c)' && printf '\r' && ask 'more lines' && Y=$(cells cell "$(term)" 'more lines' | jq .row) \
      && click 60 "$Y" && sleep 0.5 && click 60 "$Y" && ask 'Instructions of . (c)' && ask 'END-OF-TEXT' \
      && printf '\x1b' && ask '┏Agent' && touch "$RUN/ok-10" && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/c" --
    ```

    It exits 0 with no `never shown` line, and `$RUN/ok-10` exists: the agent's pane shows the instructions' first 2 lines and `… 10 more lines`; the first click selects that row and the second opens the pop-up titled `Instructions of . (c)` with the whole text down to `END-OF-TEXT`, which Escape closes.
11. The `Log` tab. In the run directory of step 10, `H scenario "$RUN" .agents/skills/pandra-verify/scenarios/claude-logs.json`, `H cli "$RUN" r --dir "$RUN/work/c" -- run . --prompt hi`, `S=$(H cli "$RUN" ps -- ps -a -q 2>/dev/null)`, then `H cli "$RUN" rs$i -- resume "$S" --prompt hi` for `i` from 1 to 6, each exiting 0, after which `H cli "$RUN" lg -- logs "$S"` lists entries up to `#42`. With `L=log-$(date +%s%N)`, `(ask '[5] Secrets' && printf '1' && ask "$S" && printf '\r' && ask 'Workspace' && printf ']' && ask '#42' && touch "$RUN/ok-11" && printf 'q'; bye) | H cli "$RUN" "$L" --pty --cols 100 --dir "$RUN/work/c" --` exits 0, `$RUN/ok-11` exists, and `cells first "$(term)" '#(\d+) '` prints `42`: the first frame that shows any entry shows the last. A tab that drew one entry a frame would print `3`.
