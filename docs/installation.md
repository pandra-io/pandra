# Installation

## With your coding agent

Paste this into your coding agent:

```
Help me install and set up Pandra. Follow the instructions at: `https://pandra.io/installation.md`. Install the CLI, install the Pandra skill for yourself, and set yourself as the default target.
```

## Prerequisites

Supported platforms:

- macOS 13 or later (arm64 and x86_64)
- Linux (x86_64 and arm64), including Alpine and distroless containers
- Windows under WSL2 using the Linux binary

Pandra is a single binary. Git 2.17 or later is needed to fetch Git sources, build inside a Git repository, or run with `--worktree`.

The optional microVM backend requires macOS 13 or later on Apple Silicon.

## Install script

```sh
curl -fsSL https://pandra.io/install.sh | sh
```

Pandra will be installed into `~/.local/bin`. To install elsewhere, set `PANDRA_INSTALL_DIR` to the desired path.

To pin a specific release in CI, add the version in the path: `https://pandra.io/$VERSION/install.sh`, with `$VERSION` replaced by the version you want to pin.

To inspect the script and verify its GitHub Actions build provenance before running it:

```sh
curl -fsSLO https://pandra.io/0.1.0/install.sh
gh attestation verify install.sh --repo pandra-io/pandra \
  --signer-workflow pandra-io/pandra/.github/workflows/release.yml --source-ref refs/tags/v0.1.0
sh install.sh
```

## Homebrew

On macOS or Linux with [Homebrew](https://brew.sh):

```sh
brew install pandra-io/tap/pandra
```

## Coding Agent integration

Once the Pandra CLI is installed, you should integrate your coding agent with Pandra, and Pandra with your coding agent.

Pandra refers to a coding agent as a "harness". The following harnesses are supported:

Harness | Referred to as
--- | ---
[Claude Code](https://claude.com/product/claude-code) | `claude-code`
[Codex](https://openai.com/codex/) | `codex`
[Pi](https://pi.dev) | `pi`
[Antigravity](https://antigravity.google/) | `antigravity`

The following commands use the name specified in the table for `$HARNESS`.

### Make Pandra use your coding agent

Pandra will automatically look for a compatible harness the first time you run it, and prompt you to use it. You can also do it explicitly:

```sh
# Optionally verify pandra recognizes your installed harness
pandra harness list
# "default" is an arbitrary name
pandra config target set default --harness $HARNESS
pandra config target use default
```

### Make your coding agent use Pandra

Install Pandra's skill:

```sh
pandra skill --harness $HARNESS
```

Run the command again after upgrading Pandra so the skill matches your installed version. See [AI agents using Pandra](automate/ai-agents.md).

## GitHub Releases

Binaries are distributed through GitHub releases.

To download a released binary directly, go to: <https://github.com/pandra-io/pandra/releases>.

## Container image

The minimal container image `ghcr.io/pandra-io/pandra:$VERSION` holds only the `/pandra` binary for [multi-stage Docker builds](integrations/containers.md). It should not be used to run Pandra directly.

## Staying up to date

To upgrade, run the install script again, or `brew upgrade pandra` if you installed with Homebrew, then reinstall Pandra's skill for any personal harness you use.

## Shell completion

To make your shell autocomplete Pandra commands, edit your shell setup as follows:

| Your shell | Edit this file | Add this line |
| --- | --- | --- |
| bash | `~/.bashrc` | `source <(pandra completion bash)` |
| zsh | `~/.zshrc` (after `compinit`) | `source <(pandra completion zsh)` |
| fish | `~/.config/fish/completions/pandra.fish` | `pandra completion fish \| source` |
| PowerShell | `$PROFILE` | `pandra completion powershell \| Out-String \| Invoke-Expression` |
