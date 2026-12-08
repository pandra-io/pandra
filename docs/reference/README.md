# Reference

The exact commands, options, and keys of this version of Pandra. The command line, the three file references, and the lists of error codes are generated from Pandra itself, so they list exactly what it accepts and prints.

- [Command line](cli.md): every command and option.
- [`pandra.toml`](pandra-toml.md): the keys of the agent definition.
- [`pandra.lock`](lockfile.md): what the lockfile records and when it is stale.
- [`pandra-guild.toml`](pandra-guild-toml.md): the keys of the guild file, which names the agents a repository works with.
- [`quest.toml`](quest-toml.md): the keys of a quest file, which holds one quest of a guild.
- [`pandra-guild.lock`](guild-lockfile.md): what the guild's lockfile pins and when it is stale.
- [`config.toml`](config-toml.md): the keys of your configuration.
- [Agent package](agent-package.md): what a package contains, and how it is identified and distributed.
- [Agent package specification](agent-package-spec.md): the normative format, for tools that produce or read packages.
- [Network and Git access](network.md): how Pandra uses your Git setup, proxies, and certificates, and what configuration reaches the runners of package servers.
- [MicroVM backend](vm.md): the requirements, limits, and errors of runs in a microVM.
- [Exit codes and errors](errors.md): every exit code, error code, and issue code.
- [Troubleshooting](troubleshooting.md): common problems and what to do about them.
- [Glossary](../glossary.md): the terms these pages use.
- [Security](security.md): what Pandra protects, what it does not, and how to report a vulnerability.
- [Experimental features](experimental.md): what it means that a feature is experimental.

For how to use them, start with the [overview](../README.md).
