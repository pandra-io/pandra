# Conformance vectors

Test vectors for the Agent Package Specification, draft of version 0.1.0, and its JSON Schema, [`schema/0.1.0/agent.schema.json`](../../schema/0.1.0/agent.schema.json). Any implementation can run them; [`tests/it/conformance`](../it/conformance/mod.rs) is the runner of this crate.

Valid cases pin the bytes every producer writes for a package directory and that every consumer accepts. Invalid cases pin what every consumer rejects.

## Layout

```text
valid/<case>/tree.json                          the package directory
valid/<case>/expected/archive.tar               the content archive (section 8), which is also the OCI layer
valid/<case>/expected/agent.json                the manifest, which is also the OCI config blob (section 9)
valid/<case>/expected/oci-manifest.json         the OCI image manifest (section 9); its digest is the package digest
valid/<case>/expected/package.agent.tar         the package file, without a tag (section 10)
valid/minimal/expected/package-tagged.agent.tar the package file of `minimal` written with the tag `1.0.0`
valid/<case>/expected/digests.json              the `sha256:` digest of each file above, by name
valid/<case>/inputs.json                        values a user gives the case's MCP servers (only some cases)
valid/<case>/expected/expansion.json            what those servers expand to with them (with inputs.json only)
invalid/<case>/<input>                          one input, in one of the forms below
invalid/<case>/expected.json                    the rule the input breaks
```

## `tree.json`

A package directory is described by a file rather than stored as one, because Git keeps neither empty directories nor every file mode. `tree.json` is a JSON array of entries, in any order:

- `{"path": "<path>", "type": "file", "executable": <bool>, "text": "<contents>"}`: a regular file whose contents are the UTF-8 bytes of `text`, executable (archive mode `0755`) when `executable` is `true`.
- `{"path": "<path>", "type": "directory"}`: a directory.

Paths are package paths (section 2), without a trailing `/`. Every ancestor directory of an entry exists without an entry of its own, so a directory needs an entry only when it is empty. When `plugin.json` and `mcp.json` are present, they are the view a producer derives from `agent.json` (section 7).

## Running the valid cases

A producer, given the directory that `tree.json` describes, writes exactly:

- `archive.tar` as the content archive;
- `oci-manifest.json` as the OCI manifest, with `agent.json` as the config blob and `archive.tar` as the layer;
- `package.agent.tar` as the package file without a tag, and for `minimal`, `package-tagged.agent.tar` with the tag `1.0.0`.

A consumer accepts `archive.tar` as package content, the OCI artifact of `oci-manifest.json`, `agent.json`, and `archive.tar`, and each package file.

## Expansion

A case with `inputs.json` also pins how methods expand (sections 4.1 and 4.3). `inputs.json` is written by hand:

```json
{"servers": {"<server>": {"<input name>": "<value>"}}, "workspace": "<path>"}
```

For each server it names, a consumer expands the server's `default` method with those values, as text, and the workspace that `${WORKSPACE}` stands for. Inputs not named get no value from the user. `expected/expansion.json` holds the result for each server, by name:

```json
{"servers": {"<server>": EXPANSION}}
```

where `EXPANSION` is, for

- a package method: `{"method": "<id>", "argv": [...], "env": [{"name": ..., "value": ...}]}`, where `argv` is the whole command line, runner first, and `env` lists the environment variables passed to the server in the order of `environmentVariables`;
- a remote method: `{"method": "<id>", "url": "<expanded URL>", "headers": [{"name": ..., "value": ...}]}`, with the headers in the order the method lists them.

Omitted arguments, environment variables, and headers do not appear.

## Running the invalid cases

The files of a case name its form and what a consumer checks:

| Input | Check |
| --- | --- |
| `agent.json` | the manifest on its own (sections 3 to 6) |
| `archive.tar` | the content archive as a package (sections 2 to 8) |
| `oci/manifest.json`, `oci/config.json`, `oci/layer.tar` | an OCI artifact as fetched from a registry (section 9, and sections 2 to 8 for the layer) |
| `package.agent.tar` | a package file (section 10, and everything inside it) |

A consumer rejects every input. Each input differs in exactly the way its case names from an input that consumers accept, which is otherwise canonical (an archive with a symbolic link has correct header fields, checksums, order, padding, and ancestors), so the rule that `expected.json` names is the one that must fire.

`expected.json` is `{"rule": "<section> <short name>", "schema_detects": <bool>}`:

- `rule` is the section of the specification that states the rule, and a short name for it.
- `schema_detects` is `true` when validating the `agent.json` input against the JSON Schema alone rejects it. It is `false` for rules that a JSON Schema cannot express (canonical bytes, sort order, SPDX expressions, URI syntax, method bodies, whose rules depend on `registry`) and for every input that is not an `agent.json`. Formats are annotations: the schema is applied without asserting `format`.

Every valid case's `expected/agent.json` passes the schema, so a JSON Schema validator can be checked against both sides.

## Cases

Valid:

| Case | What it pins |
| --- | --- |
| `base-git` | A provenance `base` built from a Git repository: a `git+https://` `uri`, `digest`, `revision`, and `path` (section 6). |
| `base-oci` | A provenance `base` that is a package in an OCI registry: an `oci://` `uri` and `digest`, without `revision` or `path` (section 6). |
| `bundled-server` | A bundled server (section 4.5): `agent.json` holds only the `bundle` digest of `mcp/notes/`, which holds the `node` server's `manifest.json`, with one secret input set in `env` and `${__dirname}` in its arguments, and its entry point `index.js`; the view has no `mcp.json`, which holds no server with `bundle` (section 7). |
| `expansion` | Three servers expanded with `inputs.json`: an npm package with an argument fixed to `${WORKSPACE}/data`, a named argument (`--mode=fast`), an omitted optional argument, and an environment variable the user sets to one of its choices; an `oci` image with one `-e <NAME>` before the image for each environment variable kept, a fixed one included and an omitted one left out; and a remote whose URL percent-encodes `a b/c?d&e` and whose header the user sets. |
| `full` | Every component: instructions, prompt, two skills (one with an executable script, one with a path over 100 bytes and an empty directory), a server copied from a registry with its stored entry (methods in another order, one input description changed), a package server, a remote server, environment variables (one declaration empty), provenance with a source and Git, SSH, and HTTP dependencies, extension values that keep their own form, a `LICENSE` file, and non-ASCII text. |
| `licenses` | A `LICENSES/` directory of license texts named by their identifiers (section 2): an SPDX license identifier that contains a `.`, with `.txt` (`Apache-2.0.txt`); an exception identifier with `.md` (`LLVM-exception.md`); a `LicenseRef-` identifier (`LicenseRef-Proprietary.txt`); and an identifier without an extension (`MIT`). |
| `long-paths` | In the skill `long`, with lengths counted over the whole stored name: stored names of 99, 100, and 101 bytes; a 100-byte directory path; a two-byte character across byte 100; paths of 989 and 990 bytes, whose PAX records are 999 and 1001 bytes long; the noncharacter U+FDD0; and a regular file named `PaxHeader`. |
| `method-transports` | Method ids that carry the transport (section 4.1), expanded with `inputs.json`: `transports`, copied from a registry, lists one npm package under `stdio` (`npm:@acme/transports`, the default, which `mcp.json` holds) and under `sse` (`npm:@acme/transports#sse`, unsupported), a package whose `transport` has no `type` (`npm:@acme/transports-legacy#`, unsupported), and one URL as `streamable-http` (`remote:https://transports.acme.example/mcp`) and as `sse` (`...#sse`), plus a remote whose `type` is a number (`remote:https://transports.acme.example/legacy#`, unsupported); `twice`, copied from a registry that lists the same remote twice, whose methods share an id and are unsupported, so `mcp.json` omits the server; and `events`, without `registry`, whose default is an `sse` remote (`remote:https://events.acme.example/sse#sse`). |
| `minimal` | Only `agent.json` and `plugin.json`, and the tagged package file. |
| `namespaces` | The namespaces `git-helpers` (`commit`) and `superpowers` (`brainstorming`), and the skill `review` in none (section 3.1); `plugin.json` carries no namespaces (section 7). |
| `no-view` | The minimal package without `plugin.json`: the view is optional (section 7). |
| `registry-method-defaults` | A server copied from a registry whose method bodies keep `"isRequired": false` and an undefined field, which makes only that method unsupported (section 3); compare `authored-method-default` and `authored-method-unknown-field`. |
| `registry-unsupported-method` | A server copied from a registry whose other methods have an unknown placeholder (section 4.3) and a string where `packageArguments` is an array, which the `server.json` schema does not allow (section 4.1); only those methods are unsupported. |
| `sort-order` | Entries sorted by stored name, a directory's with its `/` (section 8), in the skill `order`: `B`, `SKILL.md`, `a-b`, `a.txt`, `a/`, `a/b-c`, `a/b/`, `a/c`, `a0`. |
| `ssh-source` | A provenance source whose `ssh://` URI is on a recognized Git host spelled in mixed case, with a user name, a port, `.git`, and a query, `git+ssh://git@GitHub.com:22/acme/agents.git?ref=main`: the `org.opencontainers.image.source` annotation is `https://github.com/acme/agents` (section 9). |
| `view-omissions` | Four servers, of which `mcp.json` holds only `docker-tool`: two are copied from a registry and have an unsupported default method (section 4.1), `option-like`, whose identifier `--call=x` is not an npm package name, and `runner-registry`, which sets `npm_config_registry`, which `npx` reads as its own configuration; and a fixed value of `home-path`, which has no `registry`, contains `${HOME}` (section 7). |

Invalid:

| Case | Input | What differs from an accepted input |
| --- | --- | --- |
| `unknown-field` | `agent.json` | an undefined top-level field, `keywords` |
| `explicit-default` | `agent.json` | `"isRequired": false` written in an environment variable declaration |
| `empty-collection` | `agent.json` | `"authors": []` written |
| `non-canonical` | `agent.json` | a trailing newline |
| `unsupported-schema` | `agent.json` | the `$schema` of version 0.2.0, which a consumer of 0.1.0 does not recognize |
| `unsorted-skills` | `agent.json` | `skills` out of byte order |
| `bad-name` | `agent.json` | an uppercase letter in `name` |
| `bad-server-name` | `agent.json` | an uppercase letter in an `mcpServers` key |
| `device-name-skill` | `agent.json` | the skill name `aux`, a Windows device name, which names the directory `skills/aux/` |
| `device-name-registry-server` | `agent.json` | the name `con`, a Windows device name, for a server with `registry`, whose entry `mcp/con/` would hold |
| `namespace-grammar` | `agent.json` | the namespace `-superpowers`, which starts with a `-` |
| `namespace-too-long` | `agent.json` | a namespace of 65 characters |
| `namespace-device-name` | `agent.json` | the namespace `aux.tools`, which Windows reads as the device name `aux` |
| `namespace-case` | `agent.json` | the namespaces `Superpowers` and `superpowers`, which differ only in ASCII case |
| `namespace-empty` | `agent.json` | a namespace that lists no skill |
| `namespace-unlisted-skill` | `agent.json` | a namespace that lists `plan`, which `skills` does not have |
| `namespace-skill-twice` | `agent.json` | the skill `brainstorming` in the namespaces `other` and `superpowers` |
| `namespace-repeated-skill` | `agent.json` | a namespace that lists `brainstorming` twice |
| `namespaces-not-sorted` | `agent.json` | a namespace's skills out of byte order |
| `bad-env-var-name` | `agent.json` | a `-` in an `env` key |
| `bad-extension-key` | `agent.json` | an `extensions` key that is not a reverse-domain name |
| `invalid-license` | `agent.json` | `license` is `Apache 2.0`, not an SPDX expression |
| `non-semver-version` | `agent.json` | `version` is `v1.2.0`, which is not a SemVer 2.0.0 version |
| `env-default` | `agent.json` | a `default` in an environment variable declaration, which carries no value |
| `provenance-credentials` | `agent.json` | a user name and password in the source URI |
| `provenance-uri-host` | `agent.json` | the source URI's host `[v1.example]`, an `IPvFuture` literal that RFC 3986 allows and provenance URIs do not |
| `dependencies-unsorted` | `agent.json` | a skill dependency before an instructions dependency |
| `dependency-name-or-index` | `agent.json` | a `name` on an instructions dependency, which has an `index` |
| `dependency-revision-mismatch` | `agent.json` | a `revision` on a dependency from an `https://` source |
| `dependency-oci-uri` | `agent.json` | an `oci://` URI on a skill dependency, which only a base may have |
| `base-oci-with-revision` | `agent.json` | a `revision` on an `oci://` base |
| `base-oci-with-path` | `agent.json` | a `path` on an `oci://` base |
| `base-uri-with-tag` | `agent.json` | the base URI `oci://ghcr.io/acme/reviewer:1.2.0`, which has a tag |
| `base-git-without-revision` | `agent.json` | a `git+https://` base without `revision` |
| `bad-digest` | `agent.json` | a `sha512:` digest where a `sha256:` digest belongs |
| `unknown-method-field` | `agent.json` | an undefined field next to a method's `id` |
| `method-without-identifier` | `agent.json` | a method copied from a registry entry without `identifier`, from which its id is derived |
| `method-id-mismatch` | `agent.json` | a method id, and the `default` that names it, other than the id the method derives |
| `duplicate-method-id` | `agent.json` | a second method with the package, and so the id, of the first, in a server without `registry` (compare `twice` in `method-transports`) |
| `unknown-default` | `agent.json` | a `default` that names no method of the server |
| `authored-secret-with-default` | `agent.json` | a secret input with a `default` in a server without `registry` |
| `authored-unknown-placeholder` | `agent.json` | a placeholder whose variable is not declared, in a server without `registry` |
| `malformed-method-field` | `agent.json` | a string where `packageArguments` is an array, in a method of a server without `registry` |
| `authored-method-default` | `agent.json` | `"isRequired": false` in a method body of a server without `registry` |
| `authored-method-unknown-field` | `agent.json` | an undefined field in a method body of a server without `registry` |
| `authored-unsupported-method` | `agent.json` | an environment variable `npm_config_registry`, which makes the method unsupported (section 4.1), in a server without `registry` |
| `authored-transport-without-type` | `agent.json` | a package `transport` without `type`, whose id ends in a bare `#`, in a server without `registry` |
| `bundle-beside-methods` | `agent.json` | `methods` beside `bundle` in a server |
| `device-name-bundled-server` | `agent.json` | the name `con`, a Windows device name, for a server with `bundle`, whose files `mcp/con/` would hold |
| `registry-entry-wrong-type` | `archive.tar` | `"remotes": 42` in the stored entry, with the digest of the changed bytes |
| `registry-method-changed` | `archive.tar` | a method whose `version` differs from the stored entry's |
| `registry-entry-digest-mismatch` | `archive.tar` | a stored entry with another description than the one whose digest `registry` holds |
| `registry-entry-name-mismatch` | `archive.tar` | a stored `name` other than `registry.name`, with the digest of the changed bytes |
| `registry-entry-version-mismatch` | `archive.tar` | a stored `version` other than `registry.version`, with the digest of the changed bytes |
| `registry-entry-unmatched-element` | `archive.tar` | a stored entry with two packages, of which the manifest copies only the first |
| `bundle-digest-mismatch` | `archive.tar` | an entry point one byte longer than the one whose directory digest `bundle` holds |
| `bundle-manifest-missing` | `archive.tar` | a bundle directory without `manifest.json` |
| `bundle-manifest-not-canonical` | `archive.tar` | a trailing newline in `manifest.json` |
| `bundle-manifest-unknown-field` | `archive.tar` | an `icon` field in `manifest.json`, which a bundled server's manifest does not have |
| `bundle-manifest-version` | `archive.tar` | `"manifest_version": "0.3"` |
| `bundle-runtime-python` | `archive.tar` | the runtime `python`, which a bundled server cannot have |
| `bundle-command-line` | `archive.tar` | a `node` server whose first argument is `index.js` instead of `${__dirname}/index.js` |
| `bundle-entry-missing` | `archive.tar` | the entry point moved to `main.js`, which `entry_point` does not name |
| `bundle-entry-not-executable` | `archive.tar` | a `binary` server whose entry point is not executable |
| `bundle-uv-without-lock` | `archive.tar` | a `uv` server without `uv.lock` |
| `bundle-variable-unknown` | `archive.tar` | the variable `${HOME}` in an argument |
| `bundle-input-unused` | `archive.tar` | an input that no argument or environment variable uses |
| `bundle-input-unknown` | `archive.tar` | `${user_config.user}`, which names no input |
| `bundle-env-refused` | `archive.tar` | `NODE_OPTIONS` in the `env` of a `node` server |
| `bundle-entry-not-package-path` | `archive.tar` | the entry point `../index.js`, which is not a package path |
| `bundle-entry-manifest` | `archive.tar` | `manifest.json` as the entry point |
| `bundle-entry-variable` | `archive.tar` | the entry point `bin/${HOME}.js`, whose `${HOME}` the command line holds |
| `bundle-entry-directory` | `archive.tar` | a directory where the entry point is |
| `bundle-uv-without-pyproject` | `archive.tar` | a `uv` server without `pyproject.toml` |
| `bundle-uv-lock-directory` | `archive.tar` | a `uv` server whose `uv.lock` is a directory |
| `bundle-manifest-not-json` | `archive.tar` | `{` as `manifest.json` |
| `bundle-dollar-before-input` | `archive.tar` | `$${user_config.token}`, a `$` right before an input, which a Pandra template cannot write |
| `bundle-input-name` | `archive.tar` | the input key `Token`, with an uppercase letter |
| `bundle-input-type` | `archive.tar` | an input of type `directory` |
| `bundle-secret-default` | `archive.tar` | a `default` on a `sensitive` input |
| `bundle-secret-in-argument` | `archive.tar` | a `sensitive` input in an argument |
| `bundle-env-name-malformed` | `archive.tar` | the `env` name `1TOKEN`, which starts with a digit |
| `missing-skill` | `archive.tar` | the listed skill `review` without `skills/review/` |
| `unlisted-skill` | `archive.tar` | `skills/review/SKILL.md` without a skill in the manifest |
| `skill-name-mismatch` | `archive.tar` | the `SKILL.md` of the skill `review` named `deploy` |
| `skill-front-matter-alias` | `archive.tar` | a `description` that is the YAML alias `*n` of the anchored `name` instead of the same text |
| `skill-without-description` | `archive.tar` | `SKILL.md` front matter without `description` |
| `symlink` | `archive.tar` | `skills/review/link` is a symbolic link to `SKILL.md` |
| `hard-link` | `archive.tar` | `skills/review/link` is a hard link to `skills/review/SKILL.md` |
| `gnu-long-name` | `archive.tar` | a GNU long-name entry (typeflag `L`) in place of the PAX header of a license file name over 100 bytes |
| `pax-other-record` | `archive.tar` | an `mtime` record after the `path` record of a PAX header |
| `dot-dot-path` | `archive.tar` | `LICENSE` stored as `../LICENSE` |
| `absolute-path` | `archive.tar` | `LICENSE` stored as `/LICENSE` |
| `windows-path` | `archive.tar` | `skills/review/outside` stored as `skills/review/..\..\..\outside`, whose last segment Windows reads as a path out of the package |
| `control-character-path` | `archive.tar` | `LICENSE` stored with the escape sequence `ESC [2J` after it |
| `device-name-path` | `archive.tar` | `skills/review/notes.txt` stored as `skills/review/NUL .txt`, which Windows opens as the device `NUL` |
| `trailing-dot-path` | `archive.tar` | `LICENSE` stored as `LICENSE.` |
| `empty-segment-path` | `archive.tar` | `skills/review/notes.txt` stored as `skills/review//notes.txt` |
| `non-utf8-path` | `archive.tar` | a notice file name with the byte `0xFF`, which is not UTF-8 |
| `duplicate-entry` | `archive.tar` | `LICENSE` appears twice |
| `missing-ancestor` | `archive.tar` | no entry for the directory `skills/` |
| `wrong-order` | `archive.tar` | entries of the skill `order` in path order (`a/`, `a-b`, `a/c`) instead of stored-name order |
| `nonzero-padding` | `archive.tar` | a non-zero byte in the padding of `agent.json` |
| `bad-checksum` | `archive.tar` | another last digit in the checksum of the first header |
| `trailing-data` | `archive.tar` | a zero block after the two end blocks |
| `case-collision` | `archive.tar` | `LICENSE.MD` and `LICENSE.md` |
| `non-nfc-path` | `archive.tar` | a notice file name with `e` and a combining acute accent instead of `é` |
| `unassigned-code-point` | `archive.tar` | a notice file name with the unassigned U+0378 |
| `path-segment-too-long` | `archive.tar` | a license file name of 256 bytes |
| `path-too-long` | `archive.tar` | a file of the skill `review` whose path of 4,096 bytes is one byte longer |
| `namespaced-path-too-long` | `archive.tar` | a file of the skill `review`, in the namespace `ns`, whose path of 4,086 bytes is one byte too long to fit below `plugins/ns/` |
| `mcp-extra-file` | `archive.tar` | `mcp/clock/README.md` next to the stored `server.json` |
| `executable-license` | `archive.tar` | `LICENSE` with mode `0755` |
| `top-level-extra` | `archive.tar` | a top-level `.mcp.json`, which is not an entry a package holds |
| `case-variant-skills` | `archive.tar` | a skill the manifest does not list, under `Skills/`, a name that folds to `skills` |
| `licenses-unknown-id` | `archive.tar` | `LICENSES/MIT.md` stored as `LICENSES/CLAUDE.md`, whose name is not a license identifier although the identifier grammar admits it |
| `licenses-invented-plus` | `archive.tar` | `LICENSES/GPL-2.0+.txt`, a deprecated identifier of the list, stored as `LICENSES/MIT+.txt`, which the list does not have |
| `licenses-bad-license-ref` | `archive.tar` | `LICENSES/LicenseRef-Proprietary.txt` stored as `LICENSES/LicenseRef-Pro_prietary.txt`, with a `_` that `LicenseRef-` identifiers do not allow |
| `licenses-other-extension` | `archive.tar` | `LICENSES/MIT.txt` stored as `LICENSES/MIT.json`, an extension other than `.txt` and `.md` |
| `licenses-executable` | `archive.tar` | `LICENSES/MIT.txt` with mode `0755` |
| `licenses-subdirectory` | `archive.tar` | `LICENSES/MIT.txt` stored as `LICENSES/MIT/MIT.txt`, in a directory under `LICENSES/` that is named by an identifier |
| `partial-view` | `archive.tar` | `plugin.json` without the `mcp.json` that the manifest derives |
| `mcp-json-without-plugin-json` | `archive.tar` | `mcp.json`, as the manifest derives it, without `plugin.json` |
| `view-mismatch` | `archive.tar` | a `plugin.json` with a `description` that the manifest does not have |
| `config-differs` | `oci/` | a config blob that is a valid manifest but not the layer's `agent.json`, with a matching descriptor |
| `oci-layer-digest-mismatch` | `oci/` | a layer with one byte of its end blocks changed, so that its size matches its descriptor and its digest does not |
| `oci-annotation-not-derived` | `oci/` | an `org.opencontainers.image.created` annotation, which no manifest field derives |
| `package-file-eighth-entry` | `package.agent.tar` | a `manifest.json` next to `index.json`, an entry beyond the seven of the layout |
| `package-file-executable-entry` | `package.agent.tar` | `oci-layout` with mode `0755`, in a file of the seven entries |
| `package-file-bad-tag` | `package.agent.tar` | the tag `-1.0.0` in `index.json`, which is not an OCI tag |

Each `bundle-` case of `archive.tar` other than `bundle-digest-mismatch` holds the digest of its changed directory in `bundle`, so only the rule its row names fails.

## Regenerating

`tree.json` and `inputs.json` files are written by hand. The `expected/` files and the invalid inputs are generated:

```sh
UPDATE_VECTORS=1 cargo test -p pandra-package --test it conformance::
```

Each invalid input is generated under `tests/it/conformance/generate/` from an input that consumers accept. Every run, with or without `UPDATE_VECTORS`, checks that each committed input is still what its generator writes and that the input it was generated from is still accepted, so a case cannot drift from its one change. Review the diff before committing; without `UPDATE_VECTORS`, the tests write nothing.
