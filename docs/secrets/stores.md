# Secret stores

To register a secret, give its name and one flag that names its source. For every source but `--env` and `--file`, Pandra reads the value once, so a command that succeeds also shows that the store works from where you run Pandra:

```text
$ pandra config secret set slack-token --1password op://Work/Slack/token
registered secret slack-token
```

Each source takes its own flag:

| Source | Flag | What it needs | When it fails |
| --- | --- | --- | --- |
| [1Password](#1password) | `--1password op://VAULT/ITEM/FIELD` | `op` on `PATH`, signed in (or `OP_SERVICE_ACCOUNT_TOKEN`) | `op signin` |
| [Bitwarden](#bitwarden) | `--bitwarden ITEM[/FIELD]` | `bw` on `PATH`, an unlocked vault in `BW_SESSION` | `bw unlock`, or `bw login` |
| [OS keychain](#the-os-keychain) | `--keychain` | An unlocked keychain; on Linux, GNOME Keyring or KWallet | Unlock it with the system's tools |
| [AWS Secrets Manager](#aws-secrets-manager) | `--aws-secrets-manager ARN` | Credentials from AWS's standard chain | `aws sso login --profile ...` |
| [Environment variable](#environment-variables) | `--env VAR` | The variable set where Pandra runs | Export it |
| [File](#files) | `--file PATH` | A readable file | Create or mount it |
| [Command](#commands) | `--command CMD` | A command that prints the value within 30 seconds | The error shows its standard error |

An `--env` variable that is not set, or a `--file` that does not exist, is registered with a warning, because such values are often set only where runs happen, such as in CI. The keys each source writes under `[secrets.NAME]` are in the [`config.toml` reference](../reference/config-toml.md#secretsname).

On a terminal, you can leave out the flag, and Pandra asks how the value is given:

```text
$ pandra config secret set jira-token
Secret "jira-token"
? How do you want to provide it? (arrows move, enter chooses, q cancels)
> Type or paste the value
  Give its source
```

`Type or paste the value` stores the value in the [OS keychain](#the-os-keychain), as `--keychain` does, and is offered only when the keychain can take it. `Give its source` asks where the value is, then for its reference. Pandra writes nothing before your last answer, and without a terminal a missing flag is an error that lists the flags.

## Manage secrets
`pandra config secret list` lists each secret with its store, where the value is, and what uses it; `--json` adds each secret's line in the file:

```text
SECRET             STORE      REFERENCE                 OVERRIDE  USED BY
claude-work-token  keychain   pandra/claude-work-token  set       target claude-work
github-token       command    gh auth token             -         -
slack-token        1password  op://Work/Slack/token     -         mcp slack-work
```

`OVERRIDE` says whether a [`PANDRA_SECRET_<NAME>` variable](using.md#supplying-a-value-without-its-store) supplies the value. `USED BY` names each MCP configuration, target, and agent setting that refers to the secret.

To check that a secret's value can be read from where you are, without showing it:

```text
$ pandra config secret check gitlab-token
secret gitlab-token resolves (env GITLAB_TOKEN)
```

`pandra config secret check NAME` reads the value once, as a run reads it, and prints neither the value nor its length. A value that cannot be read fails with exit code 1 and the step that fixes it, such as installing `op`; for a `command` source, the error does not repeat what the command printed, since that can hold the value, and its step is the command to run yourself. `pandra config secret set` with an existing name changes its source. `pandra config secret remove NAME` removes a secret that nothing refers to. With `--force`, it also removes each `{ secret = "NAME" }` value that refers to it, in a target's or an agent's `env` or an MCP configuration's inputs, and lists each key it removed. It deletes the value only from the OS keychain ([the OS keychain](#the-os-keychain)); a value in any other store stays.

Secret values are never command-line arguments, so they stay out of shell history and process listings: `--secret` always names a logical secret. Pandra writes a value only to the OS keychain; for every other store, save the value with the store's own app or CLI first, then register where it is.

## 1Password
`--1password` takes a full secret reference: `op://VAULT/ITEM/FIELD`, or `op://VAULT/ITEM/SECTION/FIELD` for a field in a section. In the 1Password app, a field's "Copy Secret Reference" gives it. With `op` and `jq`:

```sh
# Sign in
op signin
# Find the reference: list the items of a vault, then the references of an item's fields
op item list --vault Work
op item get Slack --vault Work --format json | jq -r '.fields[].reference'
# Register the secret
pandra config secret set slack-token --1password op://Work/Slack/token
```

When several accounts are signed in and `op` cannot choose, add `--account ACCOUNT`. In CI, a service account token in `OP_SERVICE_ACCOUNT_TOKEN` works as it does for `op`.

## Bitwarden
`--bitwarden` takes an item's name, alone or with one of its fields:

| Reference | Reads |
| --- | --- |
| `Item` | the item's password |
| `Item/username` | its username |
| `Item/notes` | its notes |
| `Item/uri` | its URI |
| `Item/totp` | its current TOTP code |
| `Item/FIELD` | its custom field named `FIELD`, which must match the field's name exactly, including case |

Neither the item's name nor the field's can contain `/`, and an item name that several items share is an error from `bw`; rename one of them. With `bw` and `jq`:

```sh
# Sign in and unlock the vault, in the shell you run Pandra from
bw login
export BW_SESSION="$(bw unlock --raw)"
# Find the reference: list the names of matching items, then an item's custom field names
bw list items --search context7 | jq -r '.[].name'
bw get item context7 | jq -r '.fields[]?.name'
# Register the secret
pandra config secret set context7-api-key --bitwarden context7/api-key
```

A field name that the item does not have fails with an error that names the field and the item; list the item's field names as above to find the right one:

```text
error: secret "context7-api-key" (Bitwarden context7/foo): the tool that reads Bitwarden failed: Bitwarden: invalid response: Custom field 'foo' not found in item 'context7'
```

Pandra never asks for your master password: when the vault is locked, the error gives `bw unlock` to run. Bitwarden Secrets Manager (`bws`) is not a store.

::: security
While `bw` reads a value, the session from `BW_SESSION` is in its command line, where other processes on the machine can read it.
:::

## The OS keychain
`--keychain` uses the entry with service `pandra` and the secret's name as its account: your default keychain on macOS, and the Secret Service, such as GNOME Keyring or KWallet, on Linux. It is the one store Pandra writes, so there is no reference to find:

```sh
# Sign in: unlock the keychain with the system's tools, such as on macOS
security unlock-keychain
# Register the secret, and store its value
pandra config secret set claude-work-token --keychain
```

When the entry is empty, or with `--replace`, Pandra asks for the value with a hidden prompt, or reads it from standard input without a terminal:

```text
$ pandra config secret set claude-work-token --keychain
✓ Value for secret claude-work-token: ********
stored 108 characters in the keychain; registered secret claude-work-token
```

Pandra never unlocks a keychain: a locked one is an error. A Linux server or container usually has no Secret Service, so use another source there.

### An entry another tool stored
Pandra reads only the keychain entries it stores, under service `pandra`. To use an entry that another tool stored, register a [command](#commands) that reads it: the tool's own command, such as `gh auth token`, or the system's. On macOS:

```sh
pandra config secret set my-key --command "security find-generic-password -s SERVICE -a ACCOUNT -w"
```

On Linux:

```sh
pandra config secret set my-key --command "secret-tool lookup service SERVICE account ACCOUNT"
```

A `keychain` source with another service fails every command that reads the configuration file, and the error gives the `command` source to write in its place.

### Removing a secret deletes its entry
`pandra config secret remove` deletes the secret's keychain entry after it writes the file, as the console's `x` does. It keeps the entry while another secret in the file reads it, and says which:

```text
removed secret claude-work (its value in the OS keychain stays for secret claude-backup)
```

Another configuration file that reads the same entry, such as one you use with `--config-file`, loses its value. When the keychain is locked or cannot be reached, the secret is still removed, and a warning gives the command that deletes the entry. Changing the secret's source with `pandra config secret set`, `pandra config unset secrets.NAME`, and editing the file keep the entry, which `pandra config secret set NAME --keychain` registers again.

## AWS Secrets Manager
`--aws-secrets-manager` takes the secret's ARN, as the AWS console copies it, or its name with `--region`. `--json-key KEY` takes one top-level key of a secret stored as a JSON object, and `--profile` selects an AWS profile. With the `aws` CLI:

```sh
# Sign in
aws sso login --profile work
# Find the reference: list the ARNs of your secrets
aws secretsmanager list-secrets --profile work --query 'SecretList[].ARN' --output text
# Register the secret
pandra config secret set github-token --profile work \
    --aws-secrets-manager arn:aws:secretsmanager:us-east-1:123456789012:secret:ci/github-token-AbCdEf
```

Pandra reads the current version (`AWSCURRENT`), with credentials from AWS's standard chain.

## Environment variables
`--env VAR` reads a variable from the environment Pandra started with:

```sh
pandra config secret set github-token --env GITHUB_TOKEN
```

Agents also inherit that variable from your shell, except in a run whose target's credential reads it. To give Pandra a value that agents must not see, use [`PANDRA_SECRET_<NAME>`](using.md#supplying-a-value-without-its-store) instead, which Pandra always removes.

## Files
`--file PATH` reads the file at the start of each run that needs it, with one trailing newline removed. It suits mounted secrets, such as `/run/secrets/` in Docker and Kubernetes:

```sh
pandra config secret set slack-token --file /run/secrets/slack-token
```

## Commands
`--command CMD` runs `sh -c CMD` once at the start of a run that needs the secret and uses its standard output:

```text
$ pandra config secret set github-token --command "gh auth token"
ran `gh auth token` (40 characters); registered secret github-token
```

The command runs in the directory that holds the configuration file, with no standard input, so a command that wants you to log in fails instead of waiting:

```text
error: `gh auth token` failed (exit 1), so secret "github-token" could not be read
  gh: no oauth token found for github.com
```

Only you define a command: a `pandra` command inside a Pandra run cannot write one, and a package never defines secrets. A token that expires during a long run is not refreshed.

## How Pandra reads 1Password, Bitwarden, and AWS
Pandra reads these three stores through fnox, a tool it downloads on first use and checks against a digest built into Pandra. That first read needs the network, so with `--offline` it fails until fnox is downloaded. To use your own fnox binary, set `[fnox] path` ([`config.toml`](../reference/config-toml.md#fnox)).
