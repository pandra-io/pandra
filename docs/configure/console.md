# The console

`pandra` without a subcommand, on a terminal, opens the console: a full-screen view of your sessions, your agents, and the targets, harnesses, MCP configurations, and secrets they use. From it you set up, pull, approve, and run agents without knowing the configuration file or the commands. Each action is one a `pandra` command also performs, with the same questions and the same file edits, and the console shows that command before it saves.

To open it in an agent project:

```sh
cd ~/src/notifier
pandra
```

It opens with the focus on the Agents panel. When you open it in an agent project, the first row is that project, then each agent of `pandra agent list`, each with its state. The main pane on the right shows the selected agent: the parts it uses, then its package:

```text
┌[0] Settings────────────┐┌Agent───────────────────────────────────────────────┐
│target none · backend h…││  Status            not ready: 2 missing: tenant-id,│
└────────────────────────┘│                    token                           │
┌[1] Sessions────────────┐│  Approval          -                               │
│No sessions.            ││  Target            none                            │
│                        ││! MCP server slack                                  │
└────────────────────────┘│    Configuration   none                            │
┏[2] Agents━━━━━━━━━━━━━━┓│!   tenant-id       not set                         │
┃. (notifier)   2 missing┃│!   token           not set                         │
┗━━━━━━━━━━━━━━━━━1 of 1━┛│  Variables                                         │
┌[3] Targets - Harnesses─┐│    SLACK_CHANNEL   not set (optional)              │
│work         claude-code││────────────────────────────────────────────────────│
│                        ││Name          notifier                              │
│                        ││Version       0.1.0                                 │
│                        ││Description   Add your description here             │
└─────────────────1 of 1─┘│Digest        sha256:057c6100eca69e335ef8b368a5e1e61│
┌[4] MCP configurations──┐│              f9ceb0f87c2a8ca11d172fe3a6cb1a3b7     │
│No MCP configurations.  ││Identities    /home/me/src/notifier                 │
└────────────────────────┘│                                                    │
┌[5] Secrets─────────────┐│Instructions (38 bytes)                             │
│anthropic-work       env││  Describe what the agent does and how.             │
│notes-token          env││                                                    │
└─────────────────1 of 2─┘└────────────────────────────────────────────────────┘
enter open · s setup · r run · d dry run · p pull · x remove · ? keys · q quit
```

The samples on this page are drawn at 80 columns, show `/home/me/src/notifier` and `~/.config/pandra/config.toml` where yours show your project's directory and your configuration file, and show the public MCP Registry.

## Find your way around

The six panels down the left are, in this order, Settings, Sessions, Agents, Targets, MCP configurations, and Secrets. Settings, at the top, sums up in one row the defaults every agent uses ([change the defaults](#change-the-defaults)). A terminal at most 84 columns wide and at least 46 rows high stacks them in its top third, with the main pane below them. The Targets panel has two tabs, Targets and Harnesses, and its title names both, such as `[3] Targets - Harnesses`, with the current one marked. The panel with the focus has a heavy border, and the bottom of each panel says which row is selected, such as `2 of 3`. The main pane shows the row selected in the panel with the focus. An agent's pane has no tabs; another item's pane has tabs, and its title names them, such as `Details - Log`, with the current one marked.

The lists name an agent by its short name, such as `reviewer` for `ghcr.io/acme/reviewer`. The agent's pane, the approval and save pop-ups, and every command the console shows keep the full reference.

Each panel is as tall as its rows, counted before a filter narrows them, and the Targets panel is as tall as its longer tab, so no border moves while you type a filter or switch tabs. The Settings panel keeps its three rows. When the others do not all fit, a panel with few rows keeps its height, and the panels with more share the rest and scroll. On a terminal of fewer than 19 rows, or of 46 to 54 rows when it stacks the panels, the column has fewer than 18 rows: each panel without the focus, Settings included, then shows only its title, and the panel with the focus takes the rest.

| Key | Does |
| --- | --- |
| `0` to `5` | Focus a panel, on the tab it showed last |
| Tab and →, Shift-Tab and ← | Focus the next panel, or the one before; in the main pane, ← goes up to the panel of the item it shows |
| ↑ and ↓, or `k` and `j` | Move the selection; the main pane follows it at once |
| Enter | Focus the main pane, or act on its selected row |
| Escape | Undo the last move: back along the links you followed, or from the main pane to its panel |
| `[` and `]` | Show the previous or next tab of what has the focus: the Targets panel's own tabs, or the main pane's tabs from any other panel |
| PgUp, PgDn, Home, End | Scroll the main pane, whatever has the focus |
| Ctrl-F, Ctrl-B, Ctrl-D, Ctrl-U | Scroll the main pane a page down or up, as PgDn and PgUp do, or half a page down or up; the `Keys` pop-up and the pop-up of an agent's whole instructions or prompt scroll with them too |
| `/` | Show only the rows that hold every word you type |
| `+` and `_` | Zoom in or out on what has the focus ([screen modes](#screen-modes)) |
| `y` | Copy the selected value ([copy a value](#copy-a-value)) |
| `e` | Edit the configuration file, as `pandra config edit` does |
| `?` | List the keys that work where the focus is |
| `1` to `9` in a pop-up's numbered list | Choose the row with that number, or check or uncheck it in a list where you choose several |
| `q`, or Ctrl-C outside a question | Close the console |

The bottom line lists the keys of what has the focus, as many as fit the terminal's width, and ends with `tab next panel`, then the zoom keys that work in the current mode (`+ zoom in`, `+/_ zoom in/out`, or `_ zoom out`), then `? keys` and `q quit`. A line too narrow for them all leaves out `+ zoom in` first, then `tab next panel`, then a zoom hint with `_`, and only after them the panel's keys, from the last. `?` opens the `Keys` pop-up, which lists them all, with a box under the list that explains the selected key and names the command it runs or matches, on a row of its own that you can copy:

```text
┏Keys━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┓
┃ Agents                                                                     ┃
┃       enter  Open the agent's parts                                        ┃
┃           s  Set up this agent                                             ┃
┃           r  Run this agent                                                ┃
┃           d  Show this agent's dry run                                     ┃
┃           p  Pull an agent                                                 ┃
┃           x  Remove this agent                                             ┃
┃           g  Build the project again                                       ┃
┃                                                                            ┃
┃ ┌────────────────────────────────────────────────────────────────────────┐ ┃
┃ │Asks every question of the agent's setup, then shows what the setup     │ ┃
┃ │would write. Same as:                                                   │ ┃
┃ │  pandra config setup .                                                 │ ┃
┃ │                                                                        │ ┃
┃ │                                                                        │ ┃
┃ └────────────────────────────────────────────────────────────────────────┘ ┃
┗━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┛
```

The list scrolls to the keys that work everywhere, under `Global`, such as `+`, `_`, and `y`. The box keeps the height of the longest explanation, so the pop-up stays in place while the selection moves. Enter in the `Keys` pop-up runs the selected key, and Escape closes it.

After `/`, the bottom line shows what you type, with the cursor where the next character goes. ← and → move the cursor, Home and End take it to the start and the end, Backspace deletes the character before the cursor and Delete the one after it, and Ctrl-U clears the words. A text field in a pop-up is edited with the same keys. Enter keeps the filter, and the bottom line goes on starting with it, such as `filter: notes · esc clear`; a filter that keeps no row says `No matches.`, and Escape clears it, leaving the row you had selected selected.

Questions, forms, and confirmations open as pop-ups in the middle of the terminal, and take every key while they are open: follow the bottom line, which shows their keys. In a text field, for example, `e` and `q` are typed, and Enter answers.

A question pop-up reads as a trail of steps. At its top, a header names the part the questions are about, such as an MCP server, and the item asked about now, such as one of its inputs, with the input's description, whether it is required or secret, and what its value must be. Under a rule, each question already answered about that part, another of its items included, is marked `◇`, with its answer under it, and the question asked now is marked `◆`, in cyan, with what answers it in the gutter under it: a list numbered from `1` unless typing narrows it, its selected row marked `›`, a text field after `›`, or two choices side by side, such as `○ Yes    ● No`. Here, setting up the project's MCP server, the pop-up asks how its token is sent:

```text
┏MCP server slack━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┓
┃ Input  token  Slack bot token · required · secret                          ┃
┠────────────────────────────────────────────────────────────────────────────┨
┃ ◇ 1 answer  + New MCP configuration                                        ┃
┃ ◇ tenant-id  Value                                                         ┃
┃ │ T0123                                                                    ┃
┃ ◇ Secret                                                                   ┃
┃ │ notes-token  env                                                         ┃
┃ ◆ How is it sent?                                                          ┃
┃ │ › 1. Send the value as it is                                             ┃
┃ │   2. Send it as Bearer <value>                                           ┃
┃ │   3. Another template                                                    ┃
┃ └                                                                          ┃
┗━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┛
```

The arrows move the selection, and PgUp and PgDn page a long list. When the pop-up runs out of rows, the oldest answers fold into one row, such as `◇ 1 answer` above. On a terminal of fewer than 24 rows, only the question and its selected row or field stay, with the last row of why a typed answer was refused, and for a question without a list, such as `Allow it?`, one row of what it shows, which PgUp and PgDn page through. An input with a list of allowed values is chosen from it, and an input of more than 10 values from a list that narrows as you type, where digits, `j`, `k`, and `q` are typed too, and ← and → move in the words you typed.

A question you answer by typing says whether it is `required` or `optional`. An empty optional field shows what Enter on it leaves, such as `unset` or `pi's default`. A list offers the same as its first row, such as `Leave it unset`.

The panel with the focus, the main pane, and the Sessions panel are read again every 2 seconds, so a change you make from a shell or an editor shows without a restart. An agent's package and a session's `Log` tab follow their own row instead: the package is read again when the Agents panel finds a new package or state for the agent, and the `Log` tab starts again when its session's row changes after its stream ended. Both are also read again after a command the console handed the terminal to, and after a change.

## Screen modes

`+` zooms in on what has the focus, and `_` zooms out again. The mode stays while you move the focus:

- Normal is the layout above.
- Half gives the panel with the focus the left half of the terminal, alone, and the main pane the right half. While the main pane has the focus, it takes the whole width and the panels are hidden, as in full, so `+` goes no further. In the stacked layout, the panel with the focus takes the top half and the main pane the bottom half.
- Full gives what has the focus, a panel or the main pane, the whole terminal above the bottom line.

A panel shows more columns of its rows in the half and full modes, and in any mode when it is wide enough: the half mode's columns from 58 columns inside its border, and the full mode's from 78. The Sessions panel's full columns are those of `pandra ps -a`:

| Panel | Half adds | Full adds |
| --- | --- | --- |
| Sessions | the agent and when it was updated | also the harness and the last run's outcome |
| Agents | the harness | also the ref, such as `1.2.0` or `main`, and the origin, such as `ghcr.io/acme`, or `local` for a local name |
| Targets, Targets tab | the model | also the credential's secret |
| Targets, Harnesses tab | the version, and where it comes from: `managed`, `PATH`, or `path` | also the platform, such as `darwin-arm64` |
| Secrets | the reference | the reference |

An MCP configuration shows its name alone in every mode; its `Details` tab lists what uses it.

## Copy a value

`y` copies the selected value. In a panel, it copies what the commands take for the item: an agent's reference or local name, a part's name, a harness's `NAME@VERSION`, or a session's full ID. In the main pane, it copies the selected row's value, such as an agent's digest, or the name of the part the row names. The bottom line then says `Copied VALUE`. A row without a value, such as a heading, copies nothing and says `Nothing to copy`.

The console copies with `pbcopy` on macOS, and with the first of `wl-copy`, `xclip`, and `xsel` that it finds on Linux. When it finds none, or the program fails, such as over SSH without a display, it sends the value to your terminal in an OSC 52 sequence, which the terminal copies when it supports it, and the bottom line says `Sent VALUE to the terminal's clipboard`, since the console cannot tell whether it did. A value of more than 56,244 bytes is not sent that way, and the bottom line says `Too long to copy`.

## Set up an agent

An agent's pane, in the main pane of the screen above, shows the parts it uses as a tree, under a summary row that says whether it is ready to run, then its package, what [`pandra agent inspect`](../share/pulling.md) shows. Each row that stops the agent from running is marked `!`.

- The summary row reads `Status` and `ready` once nothing blocks the run. Otherwise it reads `not ready:` and what is left, and Enter on it, `enter fix` in the bottom line, starts a fix, which asks only about what blocks the agent: the approval when the package waits for one, then the setup's questions for the MCP servers and variables with a gap, then a list of anything left, each with what fixes it. Its pop-ups are titled `Fix AGENT`. The approval, the questions, and the save start with a checklist of the blockers, where `→` marks the rows being fixed and `✓` a given approval.
- `s` asks every question of [`pandra config setup`](setup.md), in its order, then shows what the setup would write.
- Enter on a row that names a part, such as the target or an MCP server's configuration, opens that part ([follow links between parts](#follow-links-between-parts)). On a part that is missing, Enter opens a picker of the parts that fit, which ends with `+ New target`, `+ New MCP configuration`, or `+ New secret`. Space on the `Target` row, a server's `Configuration` row, or a secret's row opens that picker whether the part is set or not.
- The package's instructions and prompt show their first 2 lines, then a row such as `… 10 more lines`, and a line longer than 200 characters ends with what it leaves out, such as `… 100 more characters`. Enter on either row opens the whole text in a pop-up.
- A picker shows each part with its state, as its panel does, and `/` narrows it. A part you create from a picker is saved together with the form that opened it, and the picker comes back with it selected. A new target's save also chooses it, and the picker closes.
- `U` takes the selected row's setting back to its default, as `pandra config unset` does, after the save pop-up shows what it would write. It works on the agent's own target and backend, a server's MCP configuration, which also removes the server's allowance, an input's value that the MCP configuration gives, a variable the agent's own table sets, and the target's credential, and the bottom line shows `U unset` on these rows only. A row whose value another table sets is not taken back from an agent's pane: a target or a backend that `[defaults]` selects, and a variable that `[defaults.env]`, a harness's `env`, or a target's `env` sets. On such a row, `U` says where the value comes from instead, such as `vm comes from defaults.backend`, and for a key of `[defaults]` also `0`, the key that focuses the Settings panel, where you change it: `vm comes from defaults.backend (0 settings)`. Once the setting is gone, the agent uses the default, and reads `not ready` only when the default leaves a gap, such as a required input without a value.
- A `Backend` row under the target shows the backend a run uses and the key that selects it, such as `vm (defaults.backend)`. When no key of the configuration file selects the backend, runs use the host and the row is left out. Enter on the row chooses `host` or `vm` for this agent alone, as `pandra config set --agent AGENT backend VALUE` does, so the agent can run on the host while `defaults.backend` is `vm`.
- A text field starts with its default or its current value, such as `claude-code` under `Target name`, with the cursor after it. Move the cursor with ← and → to edit the text anywhere, or clear it with Ctrl-U, and press Enter.
- A new secret's form asks its name, then its value or its source, as [`pandra config secret set`](../secrets/stores.md) asks.
- A value you type for a secret goes to the OS keychain from a hidden field and is never shown. Browsing the console reads no secret value. A value is read when you check a secret with `c`, when the setup walk of `s` or a fix reads the sources you chose before it shows what it would write, as `pandra config setup` does, and when a save registers a new source.

When a save leaves nothing blocking an agent, the bottom line says so, such as `Saved: notifier is ready (r run)`, and its row in the Agents panel reads `ready`.

## Check what a save writes

Before anything is written, the save pop-up shows what the change does in the words of the parts, under `Changes to` and the configuration file's path, then the commands that make the same change from a shell. Each part or agent the change touches is a heading, with a `+` row for each new value and a `-` row for each old one. One change has no exact shell form: unsetting an input, with `U` or by emptying its field, of an agent's own copy of a shared MCP configuration that replaces its server (`package`, `url`, or `command`). The commands shown write the copy with `pandra config mcp set`, which allows the copy's server before the unset, and fails when the configuration it copies does not pass the server's checks, such as one that lacks a required input. The console's save allows the server only after the unset, and only when the server passes those checks, so make that change in the console. Enter saves; Escape goes back to the form, and nothing is written. Allowing an MCP server to receive its values has a pop-up of its own, with what the server would receive above the changes and `Allow it?` at its bottom, and saves only when you select `Allow` and press Enter. For the project above, with the saved secret `notes-token` for its token, the pop-up's text reads, once scrolled with ↓:

```text
MCP server "slack" of /home/me/src/notifier would receive:
  Server    com.slack/slack-mcp 2.0.0
  Registry  MCP Registry, registry.modelcontextprotocol.io
  URL       https://mcp.slack.com/mcp
  Inputs    tenant-id  <- "T0123"
            token      <- secret notes-token (env NOTES_TOKEN)

Changes to ~/.config/pandra/config.toml
  MCP configuration notifier-slack (new)
  + tenant-id  "T0123"
  + token      secret notes-token
  Agent /home/me/src/notifier
  + MCP server slack  uses notifier-slack, allowed

The same change from a shell
  pandra config mcp set notifier-slack --agent . --server slack --secret t
    oken=notes-token --value tenant-id=T0123
────────────────────────────────────────────────────────────────────────────
◆ Allow it?
│ ○ Allow    ● Don't allow
└
```

`●` marks the selected choice, and `Don't allow` is selected at first. ← and → move between the choices, and `y` and `n` select `Allow` and `Don't allow`; neither key answers. Enter answers with the selected choice, so Enter alone goes back and writes nothing. The question stays at the bottom while ↑ and ↓ scroll the text above it, and the approval pop-up asks `Approve this agent?` the same way, with `Approve` and `Don't approve`. Every other yes or no question in the console, such as `x`'s removal, works the same way with `Yes` and `No`.

When the configuration file, or what the server would receive, changed between that pop-up and your answer, the console writes nothing and shows what the save would write now, with `Don't allow` selected again.

## Follow links between parts

A target's, an MCP configuration's, or a secret's `Details` tab shows its fields and, under `Used by`, each part that uses it directly, with the agents that reach it through that part on the rows under it. An underlined value is a link to another part, and Enter on it opens that part's main pane, with the part selected in its panel. A part its panel does not list, such as a local project outside the directory you opened the console in, opens with the focus on the panel instead, and Enter focuses its main pane. Two keys take you back:

- Escape undoes the last move: it goes back to the row you came from, one link at a time, and from a main pane that no link led to, back to its panel.
- ← goes up to the panel of the part the main pane shows, and keeps the way back, so Escape there still returns to the row you came from.

The bottom line names where each goes, such as `← MCP configurations · esc back to notifier`. Focusing a panel by its number, Tab, or an arrow in a panel clears the way back.

## Change targets, MCP configurations, and secrets

- Enter on a field that names no other part changes it in a pop-up. `n` on Secrets creates a secret; an MCP configuration is created from a server's row of an agent's pane.
- `n` on Targets asks the questions of a new target in [`pandra config setup`](setup.md#choose-or-create-the-target), in the pop-up `New target`: the harness, whether to install it, how it logs in, the credential, the model, the effort, and the target's name. A target picker's `+ New target` row asks the same questions.
- A target's `Model` is chosen from the harness's models, as [`pandra config setup`](setup.md#choose-or-create-the-target) lists them, or typed after `+ Type a model name`. For Codex, the bottom line says `Fetching codex's models...` until they are read.
- To unset an MCP configuration's input, or a target's provider, model, effort, or credential, select its row and press `U`. For an input typed as text, or a target's provider, emptying the field with Ctrl-U and pressing Enter unsets it too. A credential's unset removes the credential's variable only: the base URL variable of a `gateway` login stays, and `e` opens the file, where you can remove it. An agent whose server then lacks a required input reads `1 missing`.
- `x` removes the part together with each key that names it, such as an agent's `target`. The save pop-up shows a row for each key it unsets beside the removal's own, and the command that does the same from a shell, with `--force` when another key names the part. On a secret whose value Pandra stored in the OS keychain, the removal's row says `and its value in the OS keychain`, and the save deletes that value too, unless another secret reads it.
- `c` on a secret checks it as `pandra config secret check` does: it says whether the value can be read, never the value.
- A target or an MCP configuration that other agents use, changed from one agent's pane, asks whether to change it for all of them or to copy it under a new name for this agent only.

## Change the defaults

The Settings panel's row sums up `[defaults]`, the global defaults of the configuration file, which a command's options, an agent's own settings, its target, or its harness can override ([what overrides what](agent-settings.md#what-overrides-what)): the default target, the backend, and the number of variables `[defaults.env]` sets, such as `target work · backend host · 2 env`. A value you have not set is dim, so the row is dim until you set one. `0` focuses the panel, and Enter opens its main pane, whose `Defaults` tab has a row for each key, under the key's name in the file. A key the file leaves out shows its built-in value, dim and followed by `(built-in)`:

```text
┏[0] Settings━━━━━━━━━━━━┓┌Defaults────────────────────────────────────────────┐
┃target work · backend h…┃│target               work                           │
┗━━━━━━━━━━━━━━━━━━━━━━━━┛│backend              host (built-in)                │
┌[1] Sessions────────────┐│permission-mode      bypass                         │
│No sessions.            ││env                  2 variables                    │
│                        ││  HTTPS_PROXY        "http://proxy.corp.example:8080│
└────────────────────────┘│                     "                              │
┌[2] Agents──────────────┐│  NO_PROXY           "localhost"                    │
│. (notifier)   2 missing││hooks                true (built-in)                │
└─────────────────1 of 1─┘│instruction-sources  ["home", "pandra"]             │
┌[3] Targets - Harnesses─┐│skill-sources        [] (built-in)                  │
│work *       claude-code││preload-skills       [] (built-in)                  │
│                        ││                                                    │
...
```

A value too long for the pane goes on in the rows under it. The tab shows the first 1,000 characters of a value, then how many it leaves out, such as `… 200 more characters`, and the first 100 variables, then a row such as `… 3 more variables`; `pandra config show` shows the rest, and `y` copies the whole value.

Enter on a row changes it, and `U` takes the key back to its built-in value, as `pandra config unset defaults.KEY` does. Each change opens the save pop-up, with the command that makes it from a shell, such as `pandra config set defaults.backend vm`:

- `target` is a link: Enter opens the target, and Space chooses another one from a picker, as `pandra config target use NAME` does. When no default target is set, Enter opens the picker.
- `backend`, `permission-mode`, and `hooks` are chosen from a list of their values.
- Enter on `env` asks a new variable's name, then its value, which can be empty. `U` on `env` removes every variable. A variable's value is the text itself, never a [logical secret](../secrets/README.md), since `[defaults.env]` takes literal values only.
- Enter on a variable opens a text field with its value. Emptying the field with Ctrl-U and pressing Enter opens the save pop-up that removes the variable. A variable whose value is already empty keeps it that way, and `U` removes it.
- `instruction-sources` and `skill-sources` open a list of their sources, the ones in use checked: Space or a digit checks or unchecks a source, and Enter answers with the checked ones ([instructions and skills](instructions-and-skills.md)).
- `preload-skills` is typed as a TOML list, such as `["decide"]`. Text that is not one is refused when the save checks it, and nothing is written.

## Pull, approve, and run

- `p` asks for a reference and pulls it as [`pandra pull`](../share/pulling.md) does. A package that needs approval opens the approval pop-up, with the summary `pandra run` shows, and Enter on `Approve` approves the package shown. `Don't approve` is selected at first, so Enter alone approves nothing.
- `r` on an agent first checks what the run needs. When something is missing, the console lists it and runs nothing: Enter on a blocker opens what fixes it, and any other blocker shows the commands that fix it. When nothing is missing, the console runs `pandra run AGENT --tui` in the directory you opened the console in.
- `d` shows the agent's [dry run](../run/starting.md).
- `x` on a stored agent removes it as [`pandra agent remove`](../share/pulling.md#managing-your-store) does, after you confirm, and says what it removed, such as `Removed ghcr.io/acme/notifier 1.2.0 (package deleted)` and `Removed the approval`. When the removal leaves no other reference or local name of the agent, and the configuration file holds settings for it, such as its target, the confirmation is a list where `Cancel` is selected at first, beside `Remove it`, which keeps the settings, and `Remove it and its settings`, which shows the settings' removal in the save pop-up before it removes anything. When the command refuses because sessions use the package, the console shows why and asks `Remove it anyway?` from a list where `Cancel` is selected: choose `Remove it anyway` to remove it as `--force` does. `y` does not answer that list. On the local project's row, `x` says `The local project is not in the store` and removes nothing.

A run, a followed log, and the editor that `e` opens get the whole terminal: the console leaves the screen, the command prints what it prints from a shell, and when it ends, `Press Enter to return to the console` brings the console back where you left it.

::: security
`--yes` answers nothing in the console: every approval and every allowance needs you to select it and press Enter in its own pop-up, and a command the console hands the terminal to never gets `--yes`. When an agent's package changed after the console checked it, the run asks for approval on the terminal, as from a shell.
:::

## Sessions and harnesses

The Sessions panel, first, lists what `pandra ps -a` lists. A session's `Details` tab shows its fields and its runs, each run's skills grouped by how they reached the conversation, such as `Preloaded` and `Loaded in this run`. Its `Agent`, `Target`, and `Harness` rows are links, as an agent's parts are. Its `Log` tab shows its last 100 log entries, then the entries of its running run as they come, with the end in sight until you scroll.

| Key | Does |
| --- | --- |
| `l` | Follow its log with `pandra logs SESSION --follow` on the whole terminal; Ctrl-C ends the log, not the console |
| `R` | Resume it, after the same check as `r` |
| `x` | Stop its run, after you confirm; on a session that is not running, the bottom line says so at once, such as `Session 4b1d0e9a2c7f is not running` |
| `P` | Remove what [`pandra session prune`](../run/workspaces.md) removes, after its question, then say what it removed, such as `Removed 2 sessions and 1 quest`; the sessions it skipped open in one pop-up, each on a row of its own with why |

The Harnesses tab of the Targets panel lists what [`pandra harness list`](../harnesses/choosing.md#installing-and-pinning-versions) lists, with a row for each supported harness that is not installed. Each row ends with its state, `in use`, `pinned`, `not supported`, or `not installed`, or with nothing, such as on an installation that runs do not use. In the normal and half modes, another platform's installation, such as the VM guest's build, shows its platform after its name, such as `claude-code linux-arm64`. In the normal mode, several installations of one harness on one platform show after the name what tells them apart, such as `codex managed 0.172.0` beside `codex PATH`; the half and full modes show the version and the source in columns ([screen modes](#screen-modes)). The harness that a run of the default target uses is marked ` *`, as the default target is on the Targets tab, and Enter on a target's `Harness` row opens it.

| Key | Does |
| --- | --- |
| `i` | Install the newest stable release |
| `I` | Install a version you type |
| `u`, `U` | Pin the selected installation for every run, or remove the pin, as `pandra harness use` and `pandra harness unuse` do |
| `x` | Remove a managed installation, after you confirm |
| `D` | Make the harness the default: the default target becomes a target of that harness, created when you have none |

## Errors

When a pull, an installation with `i`, or the setup walk fails, or a change fails after you closed its pop-up, a pop-up titled `Error` opens, with the message in red and bold, then each step that fixes it, its command on the row under it so that it copies as it is. Enter closes it. A save that its check refuses, such as one with a name already in use, says why in its own form or save pop-up instead, and an installation with `I` that fails shows its error above the version field, where you can type another version or press Escape. A warning, such as one a save gives, shows in the bottom line, or in a pop-up of its own when it has several lines.

The Agents, Sessions, Targets, MCP configurations, and Secrets panels and the Harnesses tab list everything they can read beside a record they cannot use, such as a session's record or the store's record of the local names. The bottom line then says so, such as `1 warning: w shows it`, and `w` opens the warnings in a pop-up, each with the command that removes its record when there is one.

## The mouse

A click on a panel's row focuses the panel and selects the row, and a click on the selected row acts as Enter. A click on a tab shows it, and the wheel scrolls what is under the pointer. While a pop-up is open, a click outside it does nothing, and a click on a choice selects it, and a click on the selected choice chooses it.

While the console reads the mouse, your terminal selects text only while you hold its own key, such as Shift in most terminals and Option in iTerm2. To leave the mouse to the terminal, set `mouse` in the [`[console]` table](../reference/config-toml.md#console) of the configuration file:

```toml
[console]
mouse = false
```

## Color

The console colors the focus, an item's state, the question being asked, and a list's columns: the panel with the focus has a green border, the selected row a blue background, and, while the main pane or a pop-up has the focus, the row the main pane shows in the panel it follows bold text on a dark blue background. In a list, a time is blue and the columns after the name are dim. A state is green when the item can run, such as `ready`, yellow when it waits for you, such as `needs approval` or `1 missing`, and red when it failed. A row that stops an agent from running is yellow and bold whole, its `!` mark included, and only the current tab of a title is colored. The question being asked in a pop-up is cyan, a link's value is underlined, and the save pop-up's `+` rows are green and its `-` rows red. With `--color never` or `NO_COLOR`, heavy lines still mark the panel with the focus, reverse video the selected row, bold the row the main pane shows, the `!` mark each row that blocks a run, `◆` the question being asked, `›` a list's selected row, `+` and `-` the save's new and old values, and the underline each link.

## When it does not open

The console needs standard input and standard output on a terminal, and a `TERM` other than `dumb`. Elsewhere, and with `--json`, `--no-interactive`, or `PANDRA_NO_INTERACTIVE`, or when an agent runs `pandra`, `pandra` alone fails with exit code 2:

```text
error: a subcommand is required

Usage: pandra [OPTIONS] [COMMAND]

For more information, try '--help'.
```

A terminal smaller than 60 columns or 15 rows shows only `The console needs at least 60 by 15 characters`, until you make it larger. `--config-file`, `--no-config`, `--offline`, and `--color` apply as for every command. With `--no-config`, the console shows no configuration and refuses every change to the configuration file, naming `--no-config`; installing and removing a harness still work. When you close it while a pull or an installation is running, the console shows `Stopping...` and waits up to 10 seconds; a save that has started writing is always waited for.
