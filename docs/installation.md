# Installation

## Prerequisites

Supported platforms:

- macOS 13 or later (arm64 and x86_64)
- Linux (x86_64 and arm64), including Alpine and distroless containers
- Windows under WSL2 using the Linux binary

Pandra is a single binary. Git 2.17 or later is needed only to fetch Git sources, build inside a Git repository, or run with `--worktree`.

The optional microVM backend requires macOS 13 or later on Apple Silicon.

## Install script

```sh
curl -fsSL https://pandra.io/install.sh | sh
```

The install script downloads the binary for your platform, verifies its SHA-256 checksum, and installs `pandra` into `~/.local/bin` without `sudo`.

To install elsewhere, set `PANDRA_INSTALL_DIR` to the desired path.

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

The Homebrew cask installs the same binary as the install script, checked against the release's SHA-256 checksum.

## Install in your coding agent

Pandra ships with a skill that helps your coding agent use it:

```sh
pandra skill --harness claude-code
pandra skill --harness codex
pandra skill --harness pi
pandra skill --harness antigravity
```

Run the command again after upgrading Pandra so the skill matches your installed version. See [AI agents using Pandra](automate/ai-agents.md).

## GitHub Releases

Binaries are distributed through GitHub releases.

To download a released binary directly, go to: <https://github.com/pandra-io/pandra/releases>.

## Container image

The minimal container image `ghcr.io/pandra-io/pandra:$VERSION` holds only the `/pandra` binary for [multi-stage Docker builds](integrations/containers.md). It should not be used to run Pandra directly.

## Staying up to date

To upgrade, run the install script again, or `brew upgrade --cask pandra` if you installed with Homebrew, then reinstall Pandra's skill for any personal harness you use.

## Shell completion

To make your shell autocomplete Pandra commands, edit your shell setup as follows:

| Your shell | Edit this file | Add this line |
| --- | --- | --- |
| bash | `~/.bashrc` | `source <(pandra completion bash)` |
| zsh | `~/.zshrc` (after `compinit`) | `source <(pandra completion zsh)` |
| fish | `~/.config/fish/completions/pandra.fish` | `pandra completion fish \| source` |
| PowerShell | `$PROFILE` | `pandra completion powershell \| Out-String \| Invoke-Expression` |

## Next steps

Next, follow the [Quickstart](quickstart.md).
