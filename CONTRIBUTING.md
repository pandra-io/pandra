# Contributing

Pandra is developed by its own agents, which [`agents/`](agents/README.md) defines. You tell a coding agent what to change. It settles the open points with you, then runs the planner, the developer, the doc-writer, the verifier, and the reviewers through the guild's quests with `pandra quest run`, and opens a draft pull request with the result. The rules every change follows are in the agents' instructions and skills, not on this page.

## Before you start

- Rust, through rustup: `rust-toolchain.toml` selects the version.
- The two cargo plugins that `cargo xtask check` uses, at the versions CI installs: `cargo install --locked cargo-nextest --version 0.9.149` and `cargo install --locked cargo-shear --version 1.14.0`. Run the second inside the checkout, where `rust-toolchain.toml` selects the Rust version cargo-shear needs.
- Pandra itself, built from the checkout: `cargo install --locked --path crates/pandra-cli`.
- On a Mac, for the tests that run only on Linux, such as those that start a real `sshd -i`: a Linux container, such as one of colima's, from the `rust` image of `rust-toolchain.toml`'s version, with `openssh-server`, `netcat-openbsd`, `e2fsprogs`, `git`, `rsync`, and `ca-certificates` installed by `apt-get`, the two cargo plugins above, and a non-root user that owns `CARGO_HOME` and a volume for the cargo registry, since CI runs the tests as a non-root user. Start it with `docker run --init`: without an init process, two of `pandra-backend`'s ssh tests fail.
- On a Mac, for the microVM backend: the `aarch64-unknown-linux-musl` target (`rustup target add aarch64-unknown-linux-musl`), zig 0.15.1, and `cargo install --locked cargo-zigbuild --version 0.24.1`, which [Run a VM from a checkout](#run-a-vm-from-a-checkout) uses.
- A harness that Pandra runs (Claude Code, Codex, or Pi), logged in. Choose the harness and model each agent runs on, as [`agents/README.md`](agents/README.md) explains.
- pnpm, for a change to the documentation site.

## Run a VM from a checkout

A plain `cargo build` gives a `pandra` that cannot start a VM. A VM run needs the Linux build of Pandra that runs inside the VM, its guest, and macOS starts a VM only from a binary signed with the virtualization entitlement. `cargo xtask build-vm` builds `pandra` and its guest from the checkout's commit, and signs `pandra` with that entitlement.

To build Pandra and its guest, then run an agent in a VM with that build:

```sh
cargo xtask build-vm --release
target/release/pandra run github.com/pandra-io/pandra/examples/hello-world --backend vm
```

Without `--release`, the command builds `target/debug/pandra`. The binary finds its guest where Cargo built it, so it needs no `[vm] guest`.

To run the build from another directory, such as `~/.cargo/bin`, copy the binary to a new name there and rename it over `pandra`, then copy the guest beside it as `pandra-guest`:

```sh
cp target/release/pandra ~/.cargo/bin/pandra.new
mv ~/.cargo/bin/pandra.new ~/.cargo/bin/pandra
cp target/aarch64-unknown-linux-musl/release/pandra ~/.cargo/bin/pandra-guest
```

The rename matters because macOS stops a signed binary that was copied over an existing file when it starts. The guest must be a copy, not a symbolic link, since Pandra refuses a link there.

A binary built another way, such as by `cargo install`, starts a VM only once `cargo xtask sign PATH` has signed it, and needs `[vm] guest` unless a guest of its version and commit lies beside it. A binary built with `PANDRA_GUEST_SOURCE=release` downloads the guest of its version's published release, as a release does, and never looks beside itself; it uses that guest only when it was built from the release's commit with `PANDRA_BUILD_COMMIT` naming it.

## Making a change

Open the checkout in a coding agent, have it read `AGENTS.md`, and tell it what you want, such as a bug fix or a feature. It asks you only what the agents cannot decide, such as the open points of the specification and the approval of the plan.

The agents read the specification and the design documents, which the maintainers keep in a private repository, so outside this repository the guild cannot plan a change. To propose one, open an issue or a pull request, and a maintainer runs it through the guild. Report a vulnerability as [`SECURITY.md`](SECURITY.md) says, never in an issue or a pull request.
