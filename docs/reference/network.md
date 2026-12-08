# Network and Git access

Pandra reaches Git hosts with your own `git` command, and registries and other services with a client of its own that uses your proxy and certificate settings. Sharing agents through Git and registries is in [Git, registries, and package files](../share/publishing.md).

## Git

Pandra fetches Git sources with your `git` command (Git 2.17 or later), so your Git configuration, credential helpers (such as the one `gh auth setup-git` writes), SSH keys, `~/.ssh/config`, proxies, and certificates work as they do for `git clone`. `pandra auth login` refuses Git hosts.

- Git never prompts. Load SSH keys with `ssh-add` and add new hosts to `known_hosts` first; a credential or host key confirmation that would need typing fails instead. A custom SSH command (`GIT_SSH_COMMAND`, `GIT_SSH`, or `core.sshCommand`) runs as it is.
- Git is fetched over HTTPS and SSH only, so an `insteadOf` rule that rewrites a source to a plain `http://` mirror makes the fetch fail.
- Pandra rejects source URLs with embedded credentials, and Git credentials never appear in lockfiles, logs, session records, or packages.

## Proxies and certificates

Every other connection Pandra makes honors `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, and `NO_PROXY` (upper or lower case) and trusts the operating system's certificates.

- To trust an internal certificate authority as well as the public ones, add it to the system's store, or point `SSL_CERT_FILE` at a bundle that holds both.
- On Linux, `SSL_CERT_FILE` and `SSL_CERT_DIR` each replace their part of the system's store; on macOS, Pandra then trusts only the certificates they name.
- On a system with no certificate store, such as a slim container image without `ca-certificates`, Pandra uses the Mozilla root certificates built into it, unless `SSL_CERT_FILE` or `SSL_CERT_DIR` is set. A store that exists but cannot be read is an error.

Pandra has no telemetry and contacts only the services a command needs. Registry logins are in [registry credentials](../share/publishing.md#registry-credentials).

## Package servers and their registries

Pandra looks the newest version of an npm or PyPI package up only on `registry.npmjs.org` and `pypi.org`, without credentials. When a package server starts, `npx` and `uvx` install the package from the registry their own configuration names, and `docker` pulls the image from the registry the image names, Docker Hub when it names none. The runner starts in the workspace with a baseline of environment variables ([how values reach servers](../mcp-servers/allowing.md#how-values-reach-servers)), which keeps some of your proxy and certificate variables, such as `HTTPS_PROXY` and `SSL_CERT_FILE`. Its other configuration comes only from these files:

| Runner | Reads | Does not read |
| --- | --- | --- |
| `npx` | An `.npmrc` in the workspace, and your `~/.npmrc`, with the values written in them. | Variables such as `NPM_CONFIG_REGISTRY`, and your shell's value of a `${VAR}` that an `.npmrc` refers to. |
| `uvx` | Your `~/.config/uv/uv.toml` and the system's `/etc/xdg/uv/uv.toml` or, without it, `/etc/uv/uv.toml`; `~/.netrc`; the system keyring, only when one of those files sets `keyring-provider`. | A `uv.toml` or `pyproject.toml` in the workspace, `UV_*` variables, and `XDG_CONFIG_HOME`. |
| `docker` | `~/.docker/config.json`, where `docker login` keeps its credentials. | `DOCKER_CONFIG`. |

- A user who has not configured the registry that holds a package gets a package of the same name from the public registry if that version exists there: on PyPI, which has no scopes, for any name, and on npm for an unscoped name or for a scope that its owner has not claimed on `registry.npmjs.org`.
- On Pi and Antigravity CLI, a local server gets all of the harness's environment variables, so your shell's variables reach the runner too.
- On Claude Code and Codex, a variable that an `.npmrc` refers to, such as `${NPM_TOKEN}`, reaches `npx` only when the server's own `env` sets it, such as from a secret input, and the server then receives the value too.
- With the [microVM backend](vm.md), `npx` and `uvx` read the same files inside the guest, whose home directory is not yours, so your `~/.npmrc` and `~/.config/uv/uv.toml` do not reach them. A private registry must be allowed by the run's network rules, for example with `--allow-host`. An OCI package server needs a host run or a replacement.
