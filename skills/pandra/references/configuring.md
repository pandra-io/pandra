# Changing Pandra's configuration

Pandra's configuration is one file, `config.toml`: the targets (a harness, a model, and a login), the settings of each harness and of each agent, where secrets live, and the MCP configurations. Change it only when the user asks you to. Inside a run that Pandra started, every command that writes it refuses: tell the user the command to run, and do not edit the file.

Use a command when one makes the change, because it checks what an edit of the file cannot:

```sh
"${PANDRA_BIN:-pandra}" config set harnesses.claude-code.settings.permissions.allow '["Bash(npm test)", "Read"]'
"${PANDRA_BIN:-pandra}" config set defaults.instruction-sources '["home", "repo"]'
```

- A harness setting, a key under `harnesses.<name>.settings`, takes its value as TOML: `false` is a boolean, `30` a number, and a list or a table is written whole, quoted for the shell as above. Other text is a string. To set a string that reads as another TOML value, put TOML's quotes inside the shell's: `'"30"'`.
- Pandra's own lists, such as `instruction-sources` or a target's `args`, take the whole list as a TOML list of strings, as above. The list replaces the one in the file, so to add a value, give it together with the values that `config show` lists for the key.
- `config target set` defines a target, and `config secret set` where a secret lives.

When no command makes the change, edit the file itself:

```sh
"${PANDRA_BIN:-pandra}" config path
"${PANDRA_BIN:-pandra}" config validate --json
```

- `config path` prints the only file Pandra reads, which you create when it does not exist yet.
- Change only what the user asked for, and keep their comments and formatting.
- Never write a secret's value in the file. Do not touch `[allowed-servers]`, which only Pandra writes.
- Run no Pandra command that writes the configuration while you edit the file: one of the two changes can be lost.
- Then run `config validate`, which reports each problem with its line, and fix the file until it passes.

Besides the steps `SKILL.md` names, these changes stay with the user, whether a command or an edit makes them: choosing which secret an agent or a target uses, defining a secret whose value is a command's output (`config secret set --command`), and allowing an MCP server to receive values (`config mcp set` and `config mcp use`).

To see the result, `config show --agent REF --json` says what an agent needs next to what is set.
