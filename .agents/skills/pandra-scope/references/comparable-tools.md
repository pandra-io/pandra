# Comparable tools

The tools Pandra's behavior and code are checked against, by area. Codex's `codex-rs`, uv, mise, fnox, and the entries marked Rust are written in Rust, so their code also shows how to write it. A tool not listed here that solves the same problem can be read too. Read their source and documentation on GitHub, or in a local clone when there is one.

## Agent harnesses

- [Claude Code](https://code.claude.com/docs): the first harness Pandra runs; sessions, worktrees, plugins, and headless runs.
- [Codex CLI](https://github.com/openai/codex): sessions, `exec`, sandboxing, and configuration.
- [Gemini CLI](https://github.com/google-gemini/gemini-cli): sessions, extensions, and configuration.
- [Pi](https://github.com/badlogic/pi-mono): a minimal harness with packages and sessions.
- [OpenCode](https://github.com/anomalyco/opencode): an open source coding agent with a client and server split; a harness Pandra may run later.
- [DeepSeek Harness](https://github.com/deepseek-ai/deepseek-harness): DeepSeek's open source harness (`dsh`), built from plugins; a harness Pandra may run later.

## Running agents

- [omnigent](https://github.com/omnigent-ai/omnigent): launching harnesses, process and session handling, cleanup of leftovers.
- [T3 Code](https://github.com/pingdotgg/t3code): an interface that drives coding agent harnesses.
- [Harbor](https://github.com/harbor-framework/harbor): running agents in containerized environments.

## Sandboxes

Tools that run agents, or any untrusted program, behind a boundary: the reference for the microVM backend (the vm-backend design document) and for network rules and credential injection.

- [Docker Sandboxes](https://docs.docker.com/ai/sandboxes/): a microVM per sandbox for coding agents, with network policies, approvals, and credentials injected by a host proxy; not open source, so read its documentation and the [sandbox kit specification](https://github.com/docker/sandbox-kit-spec).
- [nono](https://github.com/nolabs-ai/nono): kernel-enforced sandboxing of agents on the host (Landlock and Seatbelt), with credential handling, audit, and rollback; Rust.
- [Apple Containerization](https://github.com/apple/containerization) and [container](https://github.com/apple/container): Linux containers in lightweight VMs on Virtualization.framework, with an ext4 writer on the host and an init of its own; Swift.
- [Shuru](https://github.com/superhq-ai/shuru): microVMs for agents on Virtualization.framework with a user-space network stack, an allowlist, and placeholder secrets; Rust.
- [microsandbox](https://github.com/superradcompany/microsandbox): libkrun microVMs in one binary, with network policy and credential injection on the host; Rust.
- [matchlock](https://github.com/jingkaihe/matchlock): microVM sandboxes for agents with network interception and secret placeholders; Go.
- [Gondolin](https://github.com/earendil-works/gondolin): disposable VMs with a programmable network and placeholder secrets.
- [smolvm](https://github.com/smol-machines/smolvm): microVMs with credential substitution limited to allowed hosts.
- [Lima](https://github.com/lima-vm/lima) and [vfkit](https://github.com/crc-org/vfkit): general Linux VMs on macOS, the reference for Virtualization.framework devices and disks.
- [sandbox-runtime](https://github.com/anthropic-experimental/sandbox-runtime): Claude Code's own sandbox (Seatbelt and bubblewrap) with a domain allowlist proxy; Codex's `linux-sandbox` and `network-proxy` in `codex-rs` are its counterparts.
- [coop](https://github.com/trailofbits/coop): Trail of Bits' sandbox for coding agents, with workspaces copied in and out.
- [E2B](https://github.com/e2b-dev/E2B) and [Daytona](https://github.com/daytonaio/daytona): hosted sandboxes for agents (Firecracker microVMs and containers), for how a sandbox is offered as a service.

## Packaging and distribution

- [KitOps](https://github.com/kitops-ml/kitops): packaging AI artifacts as OCI artifacts.
- [Jozu](https://jozu.com/): a registry and platform around KitOps packages.
- [APM](https://github.com/microsoft/apm) (Microsoft's Agent Package Manager): a project file that declares an agent's instructions, prompts, skills, and MCP servers as dependencies, a lockfile, installs into each harness's directories, MCP placeholders, and the approval of scripts in downloaded packages.
- [uv](https://github.com/astral-sh/uv): project files, lockfiles, caches, and command-line conventions.

## Tools, configuration, and secrets

- [mise](https://github.com/jdx/mise): tool versions, environment variables, tasks, and configuration file conventions.
- [fnox](https://github.com/jdx/fnox): secret references resolved from secret stores.

## As needed

Docker, Podman, Cargo, npm, and similar open source tools, for containers, registries, packages, and command-line conventions.
