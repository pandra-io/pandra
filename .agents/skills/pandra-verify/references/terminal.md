# Typing into a terminal

`--pty` passes your standard input to the program through a terminal, and the terminal echoes what arrives before the program turns echo off. Feed each answer only after its question is on the screen: give the command a label of its own, and before each answer poll its `terminal` file for the question, with a limit, as this login does:

```sh
L=login-$(date +%s%N)
ask() { for i in $(seq 100); do grep -qs "$1" "$(find "$RUN/evidence" -maxdepth 1 -name "*-$L")/terminal" && return; sleep 0.1; done; echo "never asked: $1" >&2; return 1; }
(ask 'Username:' && printf 'verifier\r' && ask 'Password (hidden):' && printf 'dummy-password-1\r'; sleep 5) | H cli "$RUN" "$L" --pty -- auth login HOST
```

The helper finds the label's directory with `find`, not a glob, because zsh refuses a glob that matches nothing, as this one does until the command starts.

Every question discards the keys typed before it appeared, so an answer sent before its question, piped in at once or after a fixed sleep that a loaded machine outlasts, is lost and the command waits until standard input ends. Such an answer is also echoed into the transcript, a hidden password included, which is the terminal's doing and not a finding. Pandra turns echo off before it prints a hidden question, such as `? Password (hidden): `, so an answer fed once that question appears is not echoed; type only dummy values into a hidden question all the same, and report a transcript that shows one as a finding. A key that interrupts a program, such as Ctrl-C to a TUI, waits the same way, for the line that shows the program is ready in place of the question.

A full-screen program, such as the console that `pandra` alone opens, redraws only the cells that changed, so a phrase can reach the `terminal` file in pieces, and text of an earlier frame stays in it: a `grep` misses what the screen shows and matches what it no longer shows. For such a program, give `--cols 100`, and have `ask` wait until the screen shows the text as a terminal emulator replays it, at the same width, `COLS` when another one is given, with the main screen kept apart from the alternate one:

```sh
cat > "$RUN/seen.py" <<'PY'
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
PY
term() { echo "$(find "$RUN/evidence" -maxdepth 1 -name "*-$L")/terminal"; }
ask() { for i in $(seq 150); do [ -f "$(term)" ] && uv run -q --no-project --with pyte python "$RUN/seen.py" "$(term)" "$1" && return; sleep 0.2; done; echo "never shown: $1" >&2; return 1; }
back() { for i in $(seq 150); do [ "$(grep -ao $'\x1b\\[?1049h' "$(term)" | wc -l)" -ge "$1" ] && return; sleep 0.2; done; echo "never back: $1" >&2; return 1; }
```

pyte's own `Screen` has no alternate screen: it would keep the alternate screen's last frame after the program leaves it, such as when the console hands the terminal to a command and prints `Press Enter to return to the console` on the main screen, so that an `ask` for the console's text would pass while the console takes no key. The replay above shows the main screen again once the program leaves the alternate one, and the console's text only once it is back. After a hand-over to a command that never enters the alternate screen itself, such as a followed log or the fake harness's TUI, wait with `back N` until the program has entered the alternate screen `N` times before the next `ask`, as [journeys/console.md](../journeys/console.md) does. A handed command that enters the alternate screen too, such as an editor, adds its own entry to the count, so after it count only the entries written after that hand-over's return line, `Press Enter to return to the console`.

Keep standard input open for a few seconds after the last answer, as the `sleep 5` of the login above does, because `script` passes the end of standard input on once the pipe closes, and on a loaded machine that end can reach the question before the answer is read. The question then reads `^D`, which cancels it, so a `y` is lost and an `n` proves nothing. On macOS the terminal also echoes the end of standard input, as `^D` and two backspaces at the start of `terminal` when standard input is closed. A list (`arrows move, enter chooses, q cancels`) takes the arrow keys as the terminal sends them (Down is `\x1b[B`) and Enter as `\r`. Its hint reads `arrows move, enter chooses, esc goes back, q cancels` where Escape goes back to the question before, inside `config setup`, a run's missing inputs, and a target's credential questions after their first question; send Escape (`\x1b`) alone and wait until the earlier question is shown again before the next byte, or the terminal reads it as the start of an arrow key. A typed question ends with `:` and Enter (`\r`), and Ctrl-U (`\x15`) clears its line. A yes or no question (`[y/N]` or `[Y/n]`) takes `y` or `n` without Enter, and discards the keys that follow within the next moment, so `printf y` answers it and the `\n` of `printf 'y\n'` is dropped; Enter alone takes the default. A question a run asks after another one only appears when the earlier one was asked: an approval already given is not asked again, so check the state before feeding answers blind. A command that reads nothing from standard input runs with it closed (`< /dev/null`): `config secret set` reads piped input when there is any.

A `terminal` file holds what the program wrote, cursor movements included: a list is erased by moving the cursor up and clearing the screen, an answered question is replaced by one line, `✓`, the question, and the answer (`********` for a hidden one), and progress lines are redrawn in place. Where `script` reports zero columns, Pandra wraps a question and the lines above it that belong to it at 80 columns, so a longer row, such as a summary's `Digest:` row above an approval question, breaks at a space; give `--cols N` when a step checks such a row whole. With those escapes stripped (`sed 's/\x1b\[[0-9;]*[A-Za-z]//g'` and the like) the text is readable but no longer shows what the terminal showed, so lines look glued or rows left over that the terminal erased. Read stripped text for wording only; report a layout finding (glued or misplaced lines, leftover rows, a question drawn over) only after replaying the raw `terminal` file through a terminal emulator at the terminal's width (for example Python's `pyte`, run as `uv run -q --no-project --with pyte python` where pyte is not installed, feeding the file into a `Screen` and printing its `display`; the file's first line is `script`'s own header, which ends in a bare newline, so feed it from the second line, as `tail -n +2` gives it), or after reading the escapes themselves with `cat -v`.

On Linux, `script` writes lines of its own around the program's output in the `terminal` file: first the header, `Script started on <time> [COMMAND="..." ...]`, which repeats the command's text, and after the output an empty line and `Script done on <time> [COMMAND_EXIT_CODE="0"]`. A check of what the program printed removes the header, and the empty line and footer at the end, before it compares the last line or looks for a line anywhere, since the header can hold the very text the check looks for. It reads the exit code from the step's `exit` file, never from the transcript.
