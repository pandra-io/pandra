# Agent package specification

Status: draft of version 0.1.0, which can change until 0.1.0 is released. The release follows once an implementation has validated the JSON Schema and the test vectors.

This specification defines a tool-neutral format for self-contained AI agent packages: an agent's instructions, prompt, skills, MCP server definitions and the code of the servers it bundles, hooks, and environment variable declarations, together with their provenance. A package does not depend on any particular harness or tool; Pandra is one implementation of the format.

This specification is for tools that produce or read packages. To build and run agents with Pandra, read [Agent package](agent-package.md) instead.

The key words "MUST", "MUST NOT", "SHOULD", "SHOULD NOT", and "MAY" are to be interpreted as described in RFC 2119 and RFC 8174 when they appear in all capitals.

## Who writes it

Packages are written only by tools: `pandra build` produces them from `pandra.toml`, and other implementations of this specification may produce them from their own inputs. Neither humans nor AI agents edit package contents. People look at packages through tools (`pandra agent inspect`), and AI agents read the same information as JSON. Every rule below is therefore written for producers and consumers, and is strict, so that every producer emits the same bytes for the same content (apart from whether it writes the optional view of section 7) and every consumer accepts and rejects the same packages.

Consumers MUST reject anything a conforming producer cannot produce, whether or not the rule that it breaks says so explicitly. The only variations they accept are the ones this specification permits: unsupported methods copied from a registry entry (section 4.1), the descriptive fields of a bundled server's manifest (section 4.5), the presence or absence of the compatibility view (section 7), and the tag in a package file (section 10).

## 1. Relation to other specifications

- Skills are directories in the [Agent Skills](https://agentskills.io/specification) format.
- MCP servers reuse the `Package`, `RemoteTransport`, `PositionalArgument`, `NamedArgument`, `KeyValueInput`, and `Input` shapes of the [MCP Registry `server.json`](https://static.modelcontextprotocol.io/schemas/2025-12-11/server.schema.json) schema, version 2025-12-11.
- A bundled MCP server (section 4.5) is a directory in the shape of an unpacked [MCP Bundle (MCPB)](https://github.com/modelcontextprotocol/mcpb/blob/main/MANIFEST.md), whose `manifest.json` holds a subset of MCPB manifest version 0.4.
- A package directory can also be loaded as an [Agent Plugins](https://agent-plugins.org/) 1.0.0 plugin, with a subset of its content (section 7).
- JSON documents defined here are serialized with the JSON Canonicalization Scheme (JCS, RFC 8785), with no byte order mark and no trailing newline.
- Unicode Normalization Form C and default case folding refer to Unicode 16.0.0.
- Every digest in this specification is written `sha256:` followed by the 64 lowercase hexadecimal digits of the SHA-256 hash.
- License expressions use the SPDX license expression syntax (SPDX specification 2.3, Annex D), with license and exception identifiers from the SPDX License List 3.29.0 and `LicenseRef-` identifiers.
- Distribution uses [OCI image specification](https://github.com/opencontainers/image-spec) 1.1 artifacts and the OCI image layout.
- The [NVIDIA Agent Package Specification](https://github.com/NVIDIA/agent-package-spec) draft has the same name but is a different format, for individual Agent Skills and Agent Plugins. This specification uses the same unregistered `application/vnd.agentpackage` prefix with its own `agent` subtypes, so no media type string is shared and a consumer of either format rejects the other's artifacts.

Sections 2 to 8 define the package content, independent of how it is transported. Sections 9 and 10 define how that content is distributed as an OCI artifact and as a file. Other distribution profiles can be added later without changing the content format.

## 2. Package directory

```text
agent.json               manifest; the only required entry
instructions.md          instructions
prompt.md                prompt
skills/<name>/SKILL.md   one directory per skill
mcp/<name>/server.json   the MCP Registry entry of a server that came from a registry
mcp/<name>/manifest.json the manifest of a bundled server, beside the server's files (section 4.5); nothing else is stored under mcp/
hooks/agents/<name>/...  the files an agent's own hooks run (section 3.2)
hooks/plugins/<ns>/...   the directory of a plugin whose hooks the package has (section 3.2)
plugin.json, mcp.json    optional Agent Plugins compatibility view (section 7)
LICENSE, NOTICE, ...     license and notice files
LICENSES/<id>.txt, ...   license texts named by their license identifiers (nothing else is stored under LICENSES/)
```

The top level holds only the entries above. Consumers MUST reject any other top-level entry, so that an Agent Plugins client or harness that loads the directory finds no file a producer did not write (such as `.mcp.json` or `hooks/hooks.json`). Names are compared exactly, so an entry that differs from one above only in case, such as `MCP.json` or `Skills/`, is rejected too: a case-insensitive file system would open it under that name.

- License and notice files are regular files that are not executable and whose names start with `LICENSE`, `LICENCE`, `COPYING`, or `NOTICE`.
- `LICENSES` is a directory of license texts as the [REUSE specification](https://reuse.software/spec/) stores them: regular files that are not executable, and no directories, each named `<id>.txt`, `<id>.md`, or `<id>`, such as `LICENSES/MIT.txt` or `LICENSES/LicenseRef-Proprietary.txt`. `<id>` is a license or exception identifier of the SPDX License List (section 1), spelled as the list spells it (deprecated identifiers such as `GPL-2.0+` included), or `LicenseRef-` followed by one or more characters from `[A-Za-z0-9.-]`. Consumers MUST reject any other entry under `LICENSES/`, such as `LICENSES/CLAUDE.md`.

Every path in a package:

- MUST be relative, use `/` as separator, be valid UTF-8 in Unicode Normalization Form C using only code points that have an Age in the `DerivedAge.txt` of Unicode 16.0.0 (noncharacters and private-use code points have one), and contain no empty, `.`, or `..` segments;
- MUST NOT contain, in any segment, a control character (U+0000 to U+001F or U+007F to U+009F), `\`, or `:`, and MUST NOT have a segment that ends in `.` or a space or whose name before its first `.`, without the spaces at its end, is a Windows device name (`CON`, `PRN`, `AUX`, `NUL`, `CONIN$`, `CONOUT$`, `COM0` to `COM9`, `LPT0` to `LPT9`, and `COM` or `LPT` followed by the superscript digit `¹`, `²`, or `³`, in any letter case), such as `nul.txt` or `CON .md`, so that no file system or unpacking tool reads a path as another path or device;
- MUST have no segment longer than 255 bytes and MUST NOT be longer than 4,096 bytes, the limits of common file systems, so that every package unpacks and consumers bound the work spent on one path;
- MUST appear only once, and MUST NOT equal another path in the package after Unicode default case folding is applied to both (in Normalization Form C), so that packages unpack identically on case-insensitive file systems;
- MUST name a regular file or a directory. Symbolic links, hard links, device files, and other entry types MUST NOT appear. A producer reading a directory stores a file that has several hard links as an ordinary file with its contents, once for each name.

A regular file is executable when its owner's execute permission is set (`mode & 0o100`); no other permission or ownership information is preserved. Producers reading files MUST reject a file name that is not in Normalization Form C, naming the file, and MUST NOT normalize names.

Consumers MUST NOT load components from locations other than those listed here.

## 3. Manifest

`agent.json` is a JSON object. Example, shown indented for readability:

```json
{
  "$schema": "https://pandra.io/schemas/agent-package/0.1.0.schema.json",
  "authors": ["Acme <oss@acme.example>"],
  "description": "Reviews pull requests for correctness and style",
  "env": {
    "GITHUB_REPOSITORY": { "description": "Repository to review, as owner/name", "isRequired": true },
    "LOG_LEVEL": { "description": "How much to log" }
  },
  "hooks": [{ "event": "PostToolUse", "matcher": "Edit|Write", "path": "hooks/agents/reviewer/format.sh", "timeout": 30 }],
  "license": "Apache-2.0",
  "mcpServers": { "github": { "...": "section 4" } },
  "name": "reviewer",
  "namespaces": { "superpowers": ["brainstorming", "writing-plans"] },
  "provenance": { "...": "section 6" },
  "repository": "https://github.com/acme/agents",
  "skills": ["brainstorming", "review", "writing-plans"],
  "version": "1.2.0"
}
```

| Field | Required | Meaning |
| --- | --- | --- |
| `$schema` | yes | Identifies the specification version. Consumers MUST recognize the value from a built-in list, MUST NOT fetch it, and MUST reject unsupported versions. |
| `name` | yes | 1 to 64 characters from `[a-z0-9-]`, starting and ending with a letter or digit, with no `--`. |
| `version` | no | The agent's version: an exact SemVer 2.0.0 version, as its grammar defines it (three numeric identifiers without leading zeros and optional pre-release and build parts), with no surrounding whitespace or `v` prefix, such as `1.2.0`; its numbers have no size limit. Independent of the schema version. |
| `description`, `homepage`, `repository` | no | Strings. |
| `license` | no | SPDX license expression (section 1). |
| `authors` | no | Array of strings, `Name <email>` RECOMMENDED. |
| `skills` | no | The names of the skills, sorted byte-wise, each following the `name` grammar above. A skill name names a directory and therefore MUST NOT be a Windows device name (section 2), such as `aux` or `com1`. MUST list exactly the directories under `skills/`, and each name MUST equal its directory name and the `name` in its `SKILL.md`, whose front matter MUST also have a `description` of 1 to 1024 characters, as Agent Skills requires. The keys of the front matter mapping and the values of `name` and `description` MUST NOT be YAML aliases, because aliases are not expanded, and an alias used as a key cannot be told from `name` without expanding it. Other front matter fields are not checked. |
| `namespaces` | no | The namespaces of the skills that have one: an object whose keys are namespaces and whose values are the names of the skills in that namespace, sorted byte-wise and not empty. Every name MUST be in `skills`, and a skill MUST NOT be in two namespaces; a skill in none has no namespace. A namespace is 1 to 64 characters from `[A-Za-z0-9._-]`, starting and ending with a letter or digit, and MUST NOT be a Windows device name (section 2) or equal another namespace when ASCII case is ignored, so that a consumer can write it as a directory name. A namespace says which bundle of skills a skill came with, such as a plugin's name (section 3.1). |
| `mcpServers` | no | MCP servers keyed by the name the harness sees (section 4). Names match `[a-z0-9][a-z0-9_-]*`. The name of a server with `registry` or `bundle` names the directory `mcp/<name>/` and therefore MUST NOT be a Windows device name (section 2), such as `con`. |
| `env` | no | Environment variable declarations (section 5). |
| `hooks` | no | The hooks, an array of objects (section 3.2). |
| `provenance` | no | Build provenance (section 6). |
| `extensions` | no | Tool-specific data under reverse-domain keys: two or more segments of `[A-Za-z0-9-]` joined by `.`, such as `com.example.tool`. Consumers ignore keys they do not implement. |

The instructions and the prompt, the task the agent starts with, have no manifest field; each is present when its file, `instructions.md` or `prompt.md`, exists. A consumer adds the instructions to the instructions of the harness it runs and MUST NOT let a package replace them; whether a user may configure a replacement is the consumer's own matter (Pandra's is the [`instructions-mode` setting](../configure/agent-settings.md)).

The manifest schema is closed: unknown fields anywhere outside `extensions` MUST cause the package to be rejected, with one exception: the `package` or `remote` object of a method (section 4.1) may contain fields this specification does not define, because those objects are copied unchanged from registry entries; such a field makes that method unsupported, not the package invalid. The method object around it (`id` and `package` or `remote`) is closed like the rest of the manifest. The exception covers servers with `registry` only: in a server without `registry`, the producer wrote the method bodies, which therefore contain no field this specification does not define. The manifest MUST be serialized with JCS, and consumers MUST reject a manifest whose bytes are not its own canonical serialization.

Fields equal to their default and empty collections are omitted: `isRequired` and `isSecret` in environment variable declarations and `required` in an MCP server are written only when `true`, and `authors`, `skills`, `namespaces`, `mcpServers`, `env`, `hooks`, `extensions`, `provenance.dependencies`, and `provenance` are omitted when empty. Consumers MUST reject a manifest that writes them, so that one content has one manifest. The rule covers the structures this specification defines, not values copied from a registry entry or stored under `extensions`, which keep their own form; an environment variable declaration with no fields is written as `{}`. Method bodies of a server without `registry` follow the same rule: `isRequired` and `isSecret` are written only when `true`, `format` only when it is not `string`, and `choices`, `packageArguments`, `environmentVariables`, `headers`, and `variables` only when not empty. `isRepeated` and `runtimeArguments` are never written, since their only other values make the method unsupported (section 4.1).

### 3.1 Skill namespaces

Harnesses differ in how they name a skill that came with a bundle: some present it as `<namespace>:<name>`, such as `superpowers:brainstorming`, and the bundle's own text refers to its skills that way; others know only `<name>`. A package therefore records the namespace and keeps skill names unique without it:

- The names in `skills` are unique whatever their namespaces, as the directories under `skills/` already require. Producers MUST refuse to build an agent in which two skills share a name, also when they are in different namespaces.
- A consumer that runs the agent on a harness with skill namespaces SHOULD present a skill that has a namespace as `<namespace>:<name>`, and one that has none as `<name>`. On a harness without them it presents every skill as `<name>`. Either way every skill of the package is available.
- A consumer MUST NOT rename a skill or change its `SKILL.md` `name` to carry the namespace.
- Every path of a skill that has a namespace MUST still be a package path (section 2) when `plugins/<namespace>/` is put in front of it, which limits `skills/<name>/...` to the 4,096 bytes of a path less that prefix; consumers MUST reject a package that has a longer one. A consumer that presents namespaces can then place the skill in a directory of its namespace, so every valid package can be presented.
- References to a skill inside instructions and other skills are text. A reference written as `<namespace>:<name>` matches the presented name only on a harness with namespaces; this specification does not rewrite it.

### 3.2 Hooks

A hook is a command that a consumer runs when an event of a run happens. Each object of `hooks` is one hook, and `hooks` holds at most 1,000:

| Field | Required | Meaning |
| --- | --- | --- |
| `event` | yes | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, or `Stop`, with the meaning Claude Code gives these events. |
| `matcher` | no | Which values of the event run the hook, read as Claude Code reads a matcher; only on `SessionStart`, `PreToolUse`, and `PostToolUse`. At most 1,024 bytes. A matcher made only of ASCII letters, digits, `_`, and `|` is a list of exact names separated by `|`. Any other matcher MUST be a regular expression that the parser of Rust's `regex` crate accepts. Omitted when it would be empty or `*`. |
| `path` | one of `path` and `command` | An agent's own hook: the package path of the regular file it runs, an executable file under `hooks/agents/<name>/`. |
| `command` | one of `path` and `command` | A plugin's hook: the command it runs with `/bin/sh -c`, a non-empty string without NUL. |
| `plugin` | with `command` | The plugin's name, by the grammar of a namespace (section 3), whether or not the package has skills of the plugin: its directory is `hooks/plugins/<plugin>/`, which a consumer names to the command in `CLAUDE_PLUGIN_ROOT` and `PLUGIN_ROOT`. |
| `timeout` | no | The longest the hook runs, in whole seconds from 1 to 2147483; consumers use 600 without it. |

- `hooks/` holds only the directories `agents` and `plugins`, and each of those only directories, so a client that loads the package as a plugin finds no `hooks/hooks.json`.
- A producer writes `hooks/agents/<name>/`, where `<name>` follows the `name` grammar above, with the files of an agent whose own hooks the package has, and `hooks/plugins/<plugin>/` with the whole directory of a plugin one of whose hooks it has. Consumers MUST reject a directory under `hooks/agents/` that no `path` lies in, one under `hooks/plugins/` that no hook's `plugin` names, and a hook whose `plugin` has no directory under `hooks/plugins/`.
- An agent built on another one keeps the other agent's directory under `hooks/agents/` beside its own; a producer MUST refuse to build an agent whose hooks would need two different directories of one name.
- The order of `hooks` is the order of the producer's input. Consumers deliver a hook when its event happens and its matcher matches, whatever its place.

A consumer that cannot deliver an event a hook uses on the harness it runs MUST NOT run the package there with the hook left out without the user's choice. Pandra's rules for running hooks are in [hooks](../build/hooks.md).

## 4. MCP servers

Each entry of `mcpServers` describes one server:

| Field | Required | Meaning |
| --- | --- | --- |
| `methods` | yes, unless `bundle` is present | Array of one or more execution methods (below), in the author's display order. |
| `default` | yes, unless `bundle` is present | The `id` of the author's default method. |
| `bundle` | no | Present for a bundled server, whose code the package carries (section 4.5): `{ "digest" }`. A server with `bundle` has no `methods`, `default`, or `registry`. |
| `registry` | no | Present when the server came from an MCP Registry: `{ "name", "version", "url", "digest" }`. |
| `required` | no | `true` when the agent cannot do its job without this server; written only when `true`. A consumer that runs the agent with no person present SHOULD NOT hand it a prompt while a required server is not connected (Pandra fails such a run before the prompt, see [an MCP server did not connect](troubleshooting.md#an-mcp-server-did-not-connect)). |

Example, shown indented for readability (the manifest has no whitespace), of a server from a registry entry that has one package and one remote. Here the methods keep the entry's order, `packages` first and then `remotes`; any order is allowed (section 4.2), and `default` need not be the first:

```json
{
  "default": "remote:https://api.githubcopilot.com/mcp/",
  "methods": [
    {
      "id": "oci:ghcr.io/github/github-mcp-server",
      "package": {
        "environmentVariables": [
          { "description": "Your GitHub personal access token", "isRequired": true, "isSecret": true, "name": "GITHUB_PERSONAL_ACCESS_TOKEN" }
        ],
        "identifier": "ghcr.io/github/github-mcp-server",
        "registryType": "oci",
        "transport": { "type": "stdio" },
        "version": "1.4.0"
      }
    },
    {
      "id": "remote:https://api.githubcopilot.com/mcp/",
      "remote": {
        "headers": [
          { "description": "Authorization header with authentication token (PAT or App token)", "isSecret": true, "name": "Authorization" }
        ],
        "type": "streamable-http",
        "url": "https://api.githubcopilot.com/mcp/"
      }
    }
  ],
  "registry": { "digest": "sha256:c7e2...", "name": "io.github.github/github-mcp-server", "url": "https://registry.modelcontextprotocol.io", "version": "1.4.0" },
  "required": true
}
```

The `oci` method above is unsupported (section 4.1): it has a secret input in an environment variable. It stays in the manifest because the server has a `registry`, and the `remote` method is the default.

### 4.1 Methods

A method has an `id` and exactly one of:

- `package`: a `server.json` `Package`, run locally; only the `stdio` transport is supported (see below);
- `remote`: a `server.json` `RemoteTransport` (`streamable-http` or `sse`).

The `id` is derived from the method and MUST be:

- `<registryType>:<identifier>` for packages whose `transport` `type` is `stdio`, where an `oci` identifier excludes its tag and digest (for example `npm:@modelcontextprotocol/server-filesystem`, `oci:ghcr.io/github/github-mcp-server`);
- `remote:<url>` for remotes whose `type` is `streamable-http`, with the URL exactly as written, variables included;
- for any other transport `type`, the form above followed by `#` and that type (for example `remote:https://mcp.example.com/mcp#sse`, `npm:@agent-infra/mcp-server-filesystem#streamable-http`). A remote's URL has no fragment (section 4.3), so `#` separates the transport.

A method whose transport `type` is missing or is not a string gets the form of its kind followed by `#` and nothing else (for example `npm:@acme/server#`), an id no method with a transport `type` can have, and is unsupported (below); consumers report it with the reason, so the user sees it. In a server without `registry`, producers MUST write the `type` of every method.

The `server.json` schema allows an entry to list the same method more than once. In a server with `registry`, methods that share an id are unsupported (below), since no selection or assignment could tell them apart. In a server without `registry`, ids MUST be unique, and a definition that would produce duplicate ids MUST be rejected when the package is built. Ids never depend on the order of methods, so reordering cannot change what a user's selection or assignment refers to.

Consumers run package methods with these runners, passing arguments as an array and never through a shell:

| `registryType` | Command line |
| --- | --- |
| `npm` | `npx -y <identifier>@<version> <packageArguments>` |
| `pypi` | `uvx <identifier>==<version> <packageArguments>` (the distribution name is the executable name) |
| `oci` | `docker run -i --rm -e <NAME>... <image> <packageArguments>`, with one `-e <NAME>` for each environment variable passed to the server (section 4.3 omits some), in the order of `environmentVariables`, so that Docker reads each value from its own environment variables; `<image>` is the `identifier` as given when it has a tag or a digest, and `<identifier>:<version>` otherwise |

Pinned versions:

- `npm`: an exact SemVer 2.0.0 version, as its grammar defines it (three numeric identifiers without leading zeros and optional pre-release and build parts), with no surrounding whitespace or `v` prefix, of at most 256 characters, and whose major, minor, and patch are each at most 9007199254740991 (2^53 - 1). npm reads a longer version, or one with a larger number, as a dist-tag, which its publisher can move to another release.
- `pypi`: a PEP 440 version that matches the PEP's canonical version pattern (appendix B), `^([1-9][0-9]*!)?(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*))*((a|b|rc)(0|[1-9][0-9]*))?(\.post(0|[1-9][0-9]*))?(\.dev(0|[1-9][0-9]*))?$`, so that no part of a version has another spelling: no other separators or pre-release names, no leading zeros, no local version, and no surrounding whitespace or `v` prefix.
- `oci`: an identifier with an `@sha256:` digest and no tag or `version`, or an exact SemVer tag in the identifier or `version`; when both are given they MUST agree. A tag has at most 128 characters, and a SemVer version with build metadata is not a tag, because `+` is not allowed in OCI tags.

The numbers of a pinned version have no size limit other than the ones stated above.

A method is unsupported, and consumers MUST report it and MUST NOT select it, when it uses any of these:

- another registry type;
- a transport other than `stdio` for a package;
- a remote `type` other than `streamable-http` or `sse`;
- a `runtimeHint` or `registryBaseUrl` other than the defaults for its type (`npx`/`https://registry.npmjs.org`, `uvx`/`https://pypi.org`, `docker`/`https://docker.io`);
- a version that is not pinned as stated above;
- non-empty `runtimeArguments`;
- `fileSha256`;
- `isRepeated: true`;
- an `id` that another method of the same server also has;
- `${WORKSPACE}` in a remote's `url`, or in the `value` or `default` of one of its headers or of a variable of the remote or of a header, which would send a local path to a remote host;
- a secret input in an environment variable of an `oci` package (Docker keeps environment variables' values in the container configuration);
- an environment variable `name` that does not match `[A-Za-z_][A-Za-z0-9_]*`;
- an environment variable whose `name`, compared ignoring ASCII case, the runner itself, or a tool it starts while installing the package, reads as its own configuration, whoever supplies the value, so that a method can neither select another registry, daemon, interpreter, or compiler nor run code before the named package:
  - for every type: `PATH`, `HOME`, `TMPDIR`, names starting with `LD_`, `DYLD_`, or `XDG_`, `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, `SSL_CERT_FILE`, and `SSL_CERT_DIR`;
  - for `npm`: `PREFIX`, and names starting with `NODE_` (except `NODE_ENV`), `NPM_CONFIG_`, or `COREPACK_`;
  - for `pypi`: names starting with `UV_`, `PIP_`, or `PYTHON`, and `VIRTUAL_ENV`;
  - for `oci`: names starting with `DOCKER_`, `BUILDKIT_`, or `CONTAINERS_`, and `CONTAINER_HOST`, `CONTAINER_CONNECTION`, `CONTAINER_SSHKEY`, and `REGISTRY_AUTH_FILE`, which a Docker-compatible CLI run as `docker`, such as Podman, reads to choose its service, registries, and credentials;
  - for `npm` and `pypi`, which may build the package from source: `BASH_ENV`, `ENV`, names starting with `GIT_`, `MAKE`, `MAKEFLAGS`, `MFLAGS`, `GNUMAKEFLAGS`, `CC`, `CXX`, `CPP`, `LD`, `AR`, `CFLAGS`, `CXXFLAGS`, `CPPFLAGS`, `LDFLAGS`, `LDSHARED`, `ARCHFLAGS`, `PKG_CONFIG`, `PKG_CONFIG_PATH`, `RUSTC`, `RUSTC_WRAPPER`, `RUSTFLAGS`, `PYTHON`, and names starting with `CARGO_`, `CMAKE_`, or `GYP_`, which shells, Git, make, C compilers and linkers, pkg-config, Cargo, CMake, and node-gyp read;
- a header that the HTTP client owns, `Host`, `Connection`, `Content-Length`, `Keep-Alive`, `Proxy-Connection`, `TE`, `Trailer`, `Transfer-Encoding`, or `Upgrade`, or that the MCP client sets for its transport, `Mcp-Session-Id`, `MCP-Protocol-Version`, or `Last-Event-ID`, compared ignoring ASCII case;
- an `identifier` that is not a name its registry type defines (an npm package name, optionally scoped, that does not start with `-`; a PyPI project name as PEP 508 defines it; an OCI repository name with an optional tag or digest, as the OCI distribution specification defines it), so that an identifier can never be read as an option of the runner;
- two environment variables with the same `name`, or two headers whose names are equal ignoring ASCII case;
- a header `name` that is not an HTTP token as RFC 9110 defines it;
- an npm `version` that ends in `.tgz`, `.tar`, or `.tar.gz` in any letter case, which npm would read as a local file;
- a field that this specification or the `server.json` schema defines with a value the schema does not allow (the wrong type, a value outside its enumeration, or one its pattern, length, or `not` forbids) or that is missing where the schema requires it;
- any execution field this specification does not define.

The lists of environment variables above name the configuration that the runners and the build tools they start are known to read; they are not exhaustive.

One fault makes the package invalid instead of the method unsupported: a package method whose `registryType` or `identifier`, or a remote whose `url`, is missing or not a string has no id. A missing transport `type` still gives an id, as stated above.

In a server with `registry`, unsupported methods may remain in the manifest, and the server's other methods stay usable. In a server without `registry`, whose producer wrote the methods, every method MUST be supported: producers MUST refuse to build a method that is unsupported for any reason above, and consumers MUST reject a package that has one, reporting the reason.

### 4.2 Registry entries

When `registry` is present, `mcp/<name>/server.json` MUST contain the `server` object returned by the registry for that name and version, serialized with JCS, and `registry.digest` MUST be the SHA-256 of those bytes. The methods MUST be copied from that object, one for each element of `packages` and of `remotes` and no others, in any order, without change, except that the author may set an input's `description`, and the `default` of an input that is not secret. A copied method that cannot be read as section 4.1 describes its fields, because a field it defines has a value of the wrong JSON type, a field it requires is missing (a positional argument needs a `valueHint` or a `value`, and a `streamable-http` or `sse` transport a `url`), or an argument's `type` or an input's `format` is outside its enumeration, has no inputs whose secrecy can be read, so the author may set only descriptions there. A copy that breaks only another enumeration, a pattern, or a length of the `server.json` schema, such as a remote `type` of `websocket`, a `version` that is empty or `latest`, a `fileSha256` that is not 64 hexadecimal digits, or a URL with another scheme, is still read; it is unsupported, and its author may set descriptions and the defaults of inputs that are not secret as in any other method. Before evaluating assignments or running anything, consumers MUST verify the digest, that the stored `name` and `version` match `registry`, and that every method equals the stored entry apart from those permitted changes. Consumers MUST also reject a stored object whose `name` or `version` is not a string or whose `packages` or `remotes`, when present, is not an array of objects. Consumers need not check the rest of the object against the `server.json` schema. The stored entry also lets tools verify a package offline and derive package URLs (purls) for SBOMs.

These checks prove that a package agrees with itself, not with the registry: a producer can store any object under any `name`. Consumers SHOULD NOT present a server's registry name as verified unless they have compared `registry.digest` with the digest of the entry that `registry.url` serves for that name and version. Pandra compares them when it fetches a package ([what to check](../run/trust.md#what-to-check)).

### 4.3 Inputs

Inputs are `server.json` `Input` objects with their usual meaning (`description`, `isRequired`, `isSecret`, `default`, `choices`, `format`, `value`, `variables`). Users refer to an input by its name:

- a variable's name (from `variables`);
- an environment variable's or header's `name`, when the `KeyValueInput` itself is the input;
- a named argument's `name`, or a positional argument's `valueHint`, when the argument itself is the input.

A name may appear more than once in a method only when every occurrence has the same requiredness, secrecy, format, choices, fixed value, and default; it is then one input. A variable name MUST NOT also name a direct input. A method that violates this is unsupported.

Values:

- A `value` that contains no placeholder is fixed by the author, whatever its `variables` declare. A `default` may be changed by the user.
- `choices` and `format` constrain the value an input receives from the user or from its `default`, not a value fixed by the author and not a secret value: a secret value, such as one read from a store, is passed as given, and the server rejects a bad one. A `number` is a JSON number as RFC 8259 defines it, and a `boolean` is `true` or `false`.
- A `{name}` refers, as `server.json` defines: in a `value`, to the `variables` of the same object; in a remote's `url`, to the remote's `variables`; in a package transport's `url`, to the package's arguments (by `name` or `valueHint`) and environment variables (by `name`).
- `{name}` in a `value` is replaced by the input's value. An argument, environment variable, or header whose value refers to an optional input with no value and no default MUST be omitted as a whole; in a URL the input becomes empty text. A named argument is passed as one `name=value` argument. Consumers MUST NOT expand a method whose expanded package arguments, environment variable values, header values, and URL are together longer than 1 MiB (1,048,576 bytes), so that a repeated placeholder cannot multiply a value without bound; secret values are not counted, so the bound covers the method's text and the values that are not secret.
- A header whose value after expansion contains a control character other than horizontal tab, which a request cannot carry as written, MUST NOT be sent, whether the character comes from the method, a default, or a value the user gives: the expansion fails instead.
- `${...}` is one token and never contains a placeholder: `${WORKSPACE}` is the session's workspace, and any other `${...}`, such as `${HOME}`, is literal text. `${WORKSPACE}` is expanded only in package arguments and environment variables; in a remote's URL or headers it makes the method unsupported (section 4.1). Consumers MUST NOT expand shell syntax.
- Expansion is single-pass. Values substituted into a URL are percent-encoded, every byte other than the unreserved characters of RFC 3986 (`A-Z`, `a-z`, `0-9`, `-`, `.`, `_`, `~`) becoming `%` and two uppercase hex digits, except a variable that makes up the whole scheme and authority, that is, a placeholder at the start of the URL followed by `/`, `?`, or nothing (such as `{baseUrl}/mcp`), whose value MUST itself be an absolute URL. Any other substituted value that is exactly `.` or `..` MUST be rejected, because URI readers remove such a dot segment and the segment before it whether or not its dots are percent-encoded. The expanded URL MUST be an absolute `https` or `http` URI as RFC 3986 defines it, so it is ASCII and contains no `\`, spaces, or control characters. It MUST have no user information (no `@` before the host), no fragment, and no port above 65535. Its host MUST be a DNS name (labels of letters, digits, and hyphens, as RFC 1123 allows), an IPv4 address in dotted-decimal form without leading zeros, or an IPv6 address in brackets in the form RFC 5952 recommends. A numeric host other than dotted-decimal IPv4 without leading zeros, such as `127.1` or `0x7f000001`, is rejected; any other ASCII DNS host is lowercased when the URL is expanded, before origins are compared, so that each host has one spelling. Every URI parser then reads the same host from it. The loopback hosts are `localhost`, the IPv4 addresses in 127.0.0.0/8, and `[::1]`. URL checks (HTTPS except for loopback hosts), the origins that allowed servers record, and the URL pattern of the `server.json` schema apply to the expanded URL, so a template such as `{baseUrl}/mcp` need not match that pattern.
- `{{` and `}}` stand for literal braces. Any other `{` starts a placeholder that ends at the next `}`; a `{` with no closing `}`, an empty `{}`, or a `}` that is neither part of `}}` nor the end of a placeholder makes the template malformed, which is handled like an unknown placeholder below.
- A `{name}` that does not refer to an input of the method, or a secret input used against the rules below, makes the method unsupported, so a server without `registry` cannot have one (section 4.1). (`server.json` leaves unknown placeholders unchanged; this specification does not.)

Secrets:

- An input with `isSecret: true` MUST be used only in environment variables and headers, never in arguments or URLs, and MUST NOT have a `default`. It MUST NOT have a `value` fixed by the author (one with no placeholder). A secret environment variable or header MAY have a `value` that is a template referring to variables, such as `Bearer {token}`; its variables are then secret, as the next rule states.
- Marking an environment variable or header as secret makes the variables in it secret, and a secret variable makes the environment variable or header that contains it secret. Because the occurrences of one name are one input, these rules apply across the method until nothing changes; the agreement rule above compares each occurrence's declared `isSecret`.
- Producers MUST NOT store secret values in a package.

### 4.4 Selecting a method

Consumers use the `default` method unless the user selects another method of the same server. Consumers MUST NOT switch methods without the user's selection, including after a method fails to start.

### 4.5 Bundled servers

A bundled server runs code that the package carries. Its directory `mcp/<name>/` is an unpacked MCP Bundle: its top holds `manifest.json`, and every other entry below it is one of the server's files. `bundle.digest` is the digest of the deterministic archive (section 8) of that directory, with the directory as the archive's root. Before running anything, consumers MUST verify that digest, and MUST reject a package with a bundled server that breaks any rule below, reporting the reason, because the producer wrote it.

`manifest.json` is a complete MCPB manifest of version 0.4 that MCPB's own schema accepts, so that the directory, zipped, is a valid `.mcpb` file. It is a JSON object serialized with JCS that holds exactly these fields:

| Field | Value |
| --- | --- |
| `manifest_version` | `"0.4"`. |
| `name`, `version`, `description` | Strings. |
| `author` | An object with exactly `name`, a string. |
| `server` | An object with exactly `type`, `entry_point`, and `mcp_config`. |
| `server.type` | The runtime: `node`, `uv`, or `binary`. |
| `server.entry_point` | The path of the server's entry point inside the directory, a regular file: for `binary` an executable one. It is a package path (section 2), is not `manifest.json`, and does not contain `${`, which an MCPB client would expand in `command` and `args`. |
| `server.mcp_config` | An object with exactly `command`, `args`, and `env`, the last two omitted when empty. `command` and the first arguments are the runtime's command line below; the rest of `args` are the author's arguments. `env` maps names matching `[A-Za-z_][A-Za-z0-9_]*` to strings. |
| `user_config` | The server's inputs, omitted when there are none: an object whose keys match `[a-z][a-z0-9_]*` and whose values hold exactly `type` (`string`, `number`, `boolean`, or `file`), `title` and `description`, both strings, and, when set, `default` (a string), and `required` and `sensitive`, each written only when `true`. |

`name`, `version`, `description`, `author`, and each input's `title` and `description` describe the server and take no part in running it: consumers accept any strings there and MUST NOT read them to run the server, while `bundle.digest` covers them like every other byte of the directory. A producer writes values that depend only on the server it bundles, never on the agent's `name`, `version`, or other fields, so that a new version of the agent leaves the digest unchanged. Pandra writes the server's name as `name`, `0.0.0` as `version`, `MCP server bundled in an agent package` as `description`, `unknown` as the `author`'s `name`, the input's name as `title`, and the input's description, or its name when it has none, as its `description`.

| `server.type` | `command` | Arguments before the author's |
| --- | --- | --- |
| `node` | `node` | `${__dirname}/<entry_point>` |
| `uv` | `uv` | `run`, `--project`, `${__dirname}`, `--locked`, `${__dirname}/<entry_point>` |
| `binary` | `${__dirname}/<entry_point>` | none |

A server of type `uv` also has `pyproject.toml` and `uv.lock`, regular files, at the top of its directory.

Values:

- In `args` and `env` values, `${user_config.<key>}` refers to an input, as `{name}` does in section 4.3, and `${__dirname}` stands for the absolute path of the server's directory where the consumer runs it. `${WORKSPACE}` is the session's workspace, as in section 4.3. Any other `${` makes the server invalid, because MCPB clients expand variables, such as `${HOME}`, that this specification does not have. Every other character is literal; `{` and `}` need no escaping. A `$` right before `${user_config.<key>}` also makes the server invalid, because a value of section 4.3 cannot hold a `$` right before an input: it reads `${` as the start of one token.
- An input of `type` `file` is an input of `format` `filepath`, `sensitive` is `isSecret`, and the other fields have the meaning of section 4.3, including its rules for secrets and its 1 MiB bound. A key that `args` or `env` does not use, and a `${user_config.<key>}` whose key is not in `user_config`, make the server invalid.
- An environment variable name is refused, compared ignoring ASCII case, when section 4.1 refuses it for a package of the runtime's kind: for type `node` the names it refuses for an `npm` package, for type `uv` those it refuses for a `pypi` package, and for type `binary` those it lists for every type. So `NODE_ENV` is allowed for `node`, and `NPM_CONFIG_REGISTRY` is allowed for `uv` but not for `node`.

Consumers run `command` with `args` as an array, never through a shell, with `env` set. Any other MCPB field, such as `icon`, `tools`, `compatibility`, or `platform_overrides`, and any other `manifest_version`, makes the server invalid.

## 5. Environment variable declarations

`env` maps variable names matching `[A-Za-z_][A-Za-z0-9_]*` to objects with `description`, `isRequired` (default `false`), and `isSecret` (default `false`). Declarations describe the environment variables the agent expects; they carry no value, so a package never sets the value of such a variable, which only the user's configuration and environment variables provide.

## 6. Provenance

`provenance` records how the package was built:

```json
{
  "base": { "digest": "sha256:4a7c...", "uri": "oci://ghcr.io/acme/reviewer" },
  "dependencies": [
    { "component": "skill", "digest": "sha256:9b1e...", "name": "brainstorming", "path": "skills/brainstorming", "revision": "3f1c...", "uri": "git+https://github.com/obra/superpowers" }
  ],
  "source": { "path": "reviewer", "revision": "8d2e...", "uri": "git+https://github.com/acme/agents" }
}
```

| Field | Required | Meaning |
| --- | --- | --- |
| `source` | no | The project the package was built from, present only when the project is in a Git repository that has a remote URL that can be written as a provenance URI (below), and the project's files that went into the package are those of the recorded commit: `uri` (`git+` followed by the repository's `https://` or `ssh://` URL), `revision` (the full commit, as 40 or 64 lowercase hexadecimal digits), and `path` (the project's directory inside the repository, omitted at the root). |
| `base` | no | The package this one was built on, when it had one that was not part of the same project: `uri`, `digest` (the package digest of the base, section 9), and for a base built from a Git repository `revision` and `path` as in `source`. `uri` is `git+` followed by the repository's URL, or `oci://` followed by the registry and repository of an OCI reference, without tag or digest. Only the direct base is recorded; the base's own package records its base. |
| `dependencies` | no | One entry for every external source of a component. The skill entries a base's package has are kept for the skills this package inherits from it; the base's digest covers its instructions and prompt. Omitted when there are none. |
| `dependencies[].component` | yes | `skill`, `instructions`, `prompt`, or `hooks`, the whole directory of a plugin whose hooks the package has. |
| `dependencies[].plugin` | for hooks | The plugin's name, by the grammar of a namespace. |
| `dependencies[].name` | for skills | The skill's name. |
| `dependencies[].index` | for instructions | The position of the instructions in the definition's list, an integer from 0 to 4294967295. |
| `dependencies[].uri` | yes | `git+` followed by the repository's `https://` or `ssh://` URL for a Git source, or the `https://` URL of an HTTP source. |
| `dependencies[].revision` | for Git sources | The full commit the source resolved to, as 40 or 64 lowercase hexadecimal digits. |
| `dependencies[].path` | no | The path inside the source that was used. |
| `dependencies[].digest` | yes | The `sha256:` digest of the materialized content: of the bytes for a file, and of the deterministic archive (section 8) for a directory. |

Entries are sorted byte-wise by `component` (so `hooks`, `instructions`, `prompt`, `skill`), then byte-wise by `name` or `plugin` or numerically by `index`. Local sources are not listed. Every `path` in provenance has no empty, `.`, or `..` segment between `/`, and starts with neither `/`, `\`, nor a letter followed by `:`.

Every provenance URI is `https://` or `ssh://`, after `git+` for a Git source, followed by an authority and an optional path and query, or `oci://` followed by a registry host with an optional port and a repository name, as the OCI distribution specification defines them, in lowercase and with no tag, digest, query, or user information. The authority is a host and an optional `:` followed by zero or more digits (one or more after an `oci://` host, as the OCI reference grammar has a port), and for `ssh://` an optional user name and `@` before the host; the user name uses only the characters RFC 3986 allows in user information. The host is a DNS name (dot-separated labels of 1 to 63 letters, digits, and hyphens that neither start nor end with a hyphen, as RFC 1123 allows) or an IPv6 address in brackets; other forms RFC 3986 allows, such as `IPvFuture` literals or names with `_` or `!`, are rejected. The path and query use only the characters RFC 3986 allows in a URI, without `[` and `]`, and there is no fragment. A provenance URI carries no credentials: an `https://` URI has no user information, and the user name of an `ssh://` URI has no `:` and so no password.

Provenance is informational and unsigned inside the package. It describes the inputs, not the tool that built the package: the builder's name and version, which differ between producers and releases, belong in a build attestation attached to the OCI artifact (section 9). Provenance MUST NOT contain the builder, timestamps, user names, or absolute paths, so identical inputs produce identical packages with any conforming producer, apart from whether it writes the optional view of section 7.

## 7. Agent Plugins compatibility view

Producers MAY generate, from the manifest, a view for [Agent Plugins 1.0.0](https://agent-plugins.org/) clients. A package either has no view, or has `plugin.json` and, when a server qualifies, `mcp.json`, exactly as derived below; consumers MUST reject a package with only part of the view or with a view that differs from the one derived from its manifest.

- `plugin.json`, valid against `https://agent-plugins.org/schemas/1.0.0/plugin.schema.json`, with `$schema` set to that URL, and `name`, `version`, `description`, `homepage`, `repository`, and `license` copied from the manifest when present. When `authors` is present, `author` is built from its first entry: an entry that ends with an address in angle brackets after a space (`Name <email>`) becomes `{ "email": "email", "name": "Name" }`, and any other entry becomes `{ "name": "<the entry>" }`. No other fields are written; the 1.0.0 manifest schema accepts no fields beyond those it defines.
- `mcp.json`, valid against `https://agent-plugins.org/schemas/1.0.0/mcp.schema.json`, with `$schema` set to that URL, containing only the servers without `bundle` whose default method is supported and can be expressed with literal values: a package method whose arguments and environment variables all have values fixed by the author and that uses no `${WORKSPACE}`, written as a `stdio` server with the `command` and `args` of the runner command line in section 4.1 and, when it sets environment variables, `env` with their values; or a remote whose URL contains no placeholder and whose headers are all fixed by the author, written as a `streamable-http` or `sse` server with its `url` and, when it has headers, `headers`. The servers are the values of `mcpServers`, keyed by server name. A server whose written values contain `${` is not expressible either, because Agent Plugins clients expand `${...}` where this specification keeps it literal, nor is one whose expansion with no user values fails (section 4.3), such as a remote with a fixed header value that contains a control character. Producers MUST validate each server against the schema and omit any that does not conform. `mcp.json` is written only when at least one server qualifies.

Both files are serialized with JCS, so the view, when present, is fully determined by the manifest. The package's name rules are a subset of Agent Plugins' plugin name rules, so the generated `plugin.json` is always valid.

These files are views. Consumers of this specification MUST read `agent.json` and MUST NOT load `plugin.json` or `mcp.json`. An Agent Plugins client that loads the directory receives the skills and the expressible MCP servers, but not the instructions, the prompt, the environment variable declarations, the hooks, or the other servers; this is not full agent compatibility. The view carries no namespaces either: such a client presents every skill under the one plugin the directory is, whatever `namespaces` says.

## 8. Deterministic archives

The package content is an uncompressed tar archive of the package directory. Compression is left to transport and storage, because compressed bytes differ between implementations.

- Entries are sorted by their stored names, byte-wise. A directory's stored name ends with `/`, which takes part in the comparison, as in Git's tree order: `a-b`, `a/`, `a/c`. Every ancestor directory of an entry has its own entry, so each directory appears before its contents; the root has no entry, and empty directories are kept.
- Typeflags are `0` (the character) for regular files and `5` for directories.
- Directories have mode `0755`; regular files have mode `0644`, or `0755` when executable.
- Modification times, user IDs, and group IDs are `0`; user and group names are empty; device numbers are `0`; there are no extended attributes.
- Entries use the ustar format with magic `ustar\0` and version `00`. Numeric fields, `chksum` included, are zero-padded octal followed by one NUL and fill their field: seven digits for `mode`, `uid`, `gid`, `chksum`, `devmajor`, and `devminor`, and eleven for `size` and `mtime`. The checksum is the sum of the header's bytes with the `chksum` field counted as eight spaces. `linkname`, `uname`, `gname`, `prefix`, and the unused bytes at the end of the header are zero.
- A stored name of up to 100 bytes is written in the `name` field, zero-padded when shorter; the prefix field is never used.
- A longer stored name is preceded by one PAX extended header (typeflag `x`) whose `name` is the fixed string `PaxHeader`, with mode `0644` and the other fields as above. Its data is exactly one record, `<length> path=<stored name>\n`, where `<length>` is the smallest decimal number, written without leading zeros, that equals the byte length of the whole record including its own digits, and its `size` is that length. The ustar header that follows stores the first 100 bytes of the stored name, even when that splits a UTF-8 character. PAX headers appear nowhere else.
- Directories have size `0` and no data. File and PAX data are padded with zero bytes to a multiple of 512 bytes. File contents are stored byte for byte. A file larger than the `size` field can represent (8,589,934,591 bytes) cannot be packaged.
- The archive ends with the two zero blocks required by the format and no further bytes.

The rules of section 2 and the uniqueness of paths apply to the entries after PAX headers are applied, with the trailing `/` of directory names removed; PAX headers are not entries. Consumers MUST reject an archive that contains two entries for the same path, entries that violate section 2, or any byte that differs from what these rules produce. Identical package directories MUST produce byte-identical archives; the test vectors in `crates/pandra-package/tests/vectors` of the Pandra repository pin them.

## 9. OCI distribution

A package is an OCI image manifest:

| Part | Value |
| --- | --- |
| `artifactType` | `application/vnd.agentpackage.agent.v1` |
| `config` | the bytes of `agent.json`, media type `application/vnd.agentpackage.agent.config.v1+json` |
| `layers` | exactly one: the content archive, media type `application/vnd.agentpackage.agent.content.v1.tar` |

The media types are not registered yet; they will be registered with IANA before version 1.0.0 of this specification. The `v1` in these media types names the representation generation and changes only when the OCI representation changes incompatibly, not with every version of this specification; the `$schema` of the manifest identifies the specification version.

- The OCI manifest is serialized with JCS and contains exactly `schemaVersion` (`2`), `mediaType` (`application/vnd.oci.image.manifest.v1+json`), `artifactType`, `config`, `layers`, and `annotations`. An OCI manifest of a package never has a `subject`; signatures and attestations refer to the package, not the other way round. Descriptors contain only `mediaType`, `digest`, and `size`. The package is identified by the digest of the OCI manifest.
- The config blob MUST be byte-identical to `agent.json` in the content archive, so registries and tools can read the manifest without downloading the content. Consumers MUST reject a package where they differ.
- Annotations are derived only from the manifest and provenance: `org.opencontainers.image.title` from `name`, `org.opencontainers.image.version` from `version`, `org.opencontainers.image.description` from `description`, `org.opencontainers.image.licenses` from `license`, `org.opencontainers.image.source` from `provenance.source.uri`, and `org.opencontainers.image.revision` from `provenance.source.revision`. Producers MUST set each of these exactly when its source field is present, and MUST NOT set any other annotation, including `org.opencontainers.image.created`.
- `org.opencontainers.image.source` is `provenance.source.uri` without its `git+` prefix, so that registries can link the package to its repository. On `github.com`, `gitlab.com`, `bitbucket.org`, and `codeberg.org`, an `ssh://` URI is written instead as the `https://` URL of the repository: `https://`, the host, and the path without one trailing `.git`, leaving out any user name and port, so `git+ssh://git@github.com/acme/agents.git` becomes `https://github.com/acme/agents`. These hosts are recognized without regard to ASCII case, and the URL has the host in lowercase and leaves out any query, so `git+ssh://git@GitHub.com/acme/agents.git?ref=main` becomes `https://github.com/acme/agents` too.
- Signatures, attestations (for example SLSA provenance), and SBOMs attach to the package's OCI manifest through the OCI referrers API using `subject`.

## 10. Package file

A package file is an OCI image layout containing one package, archived with the rules of section 8. It is a narrowed profile: it contains exactly these entries, in this order, and nothing else, with directories `0755` and every file `0644`:

```text
blobs/
blobs/sha256/
blobs/sha256/<hex>     the OCI manifest, the config blob, and the content archive,
blobs/sha256/<hex>     sorted by their hex digests, not by role
blobs/sha256/<hex>
index.json
oci-layout
```

- `oci-layout` is exactly `{"imageLayoutVersion":"1.0.0"}`.
- `index.json` is serialized with JCS and is exactly `{"manifests":[DESCRIPTOR],"mediaType":"application/vnd.oci.image.index.v1+json","schemaVersion":2}`, where `DESCRIPTOR` has `digest`, `mediaType` (`application/vnd.oci.image.manifest.v1+json`), and `size` of the OCI manifest. When the file is written with a tag, the descriptor also has `annotations` with exactly one entry, `org.opencontainers.image.ref.name`, whose value is a valid OCI tag; without a tag, `annotations` is absent. The tag is the only variation.

The file extension is `.agent.tar`, which states that the file is a tar archive. Loading a package file into a registry or store MUST preserve the OCI manifest digest.

## 11. Versioning

- Releases of this specification follow SemVer (`MAJOR.MINOR.PATCH`), starting at 0.1.0; 1.0.0 follows evidence from independent implementations.
- `$schema` names the validation and interpretation contract, not the document's release. Its URL is `https://pandra.io/schemas/agent-package/<version>.schema.json` with the release that introduced the contract, so packages written under 0.1.1 or 0.1.2 still use the 0.1.0 URL. There is no `latest` alias, and a published schema never changes. Consumers compare `$schema` as an identifier and never fetch it. `pandra schema agent-package` prints the schema, and each Pandra release carries it as the asset `agent-package.schema.json`, which the URL redirects to.
- A patch release contains only errata, examples, and test vectors. It never changes which packages are accepted, how they are interpreted, or their canonical bytes.
- Before 1.0.0, a minor release may be incompatible with the previous one. From 1.0.0, minor releases only add optional fields, and incompatible changes need a new major version.
- Consumers MUST reject a `$schema` they do not recognize; they MAY accept other contracts only by recognizing each explicitly. Implementations document which contracts they read.

## 12. Security considerations

- A package is code. Its instructions, skill scripts, hooks, and MCP servers, a bundled server's own code included, can do anything the user running them can, and a hook runs without the model asking for it. Consumers SHOULD show what a package will run before running one fetched from a remote source for the first time (Pandra's approval is described in [approving an agent](../run/trust.md#approving-an-agent)).
- Consumers MUST validate the whole package (paths, entry types, manifest, digests) before writing any of it to disk, and SHOULD limit total size and entry count.
- A package's digest proves its content, not its publisher; use signatures for publisher identity.
