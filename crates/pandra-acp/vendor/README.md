# Vendored ACP schema

`schema.json` is the JSON Schema of the Agent Client Protocol, version 1, as published with release v1.17.0 of the protocol's repository. It is committed byte for byte and read only by tests, with `include_str!`: `pandra-test-support`'s `assert_valid_acp` validates every message the endpoint writes against it. The message types in `src/message.rs` are Pandra's own, written after this schema; no part of the upstream source is copied.

| File | Upstream | SHA-256 |
|---|---|---|
| `schema.json` | <https://raw.githubusercontent.com/agentclientprotocol/agent-client-protocol/v1.17.0/schema/v1/schema.json> | `e747a7bec3c02708b70885bf3cccac5c72fa421390dd7e85758fd61e33b1ae21` |

The schema is published under the Apache License 2.0 by the Agent Client Protocol's authors (<https://github.com/agentclientprotocol/agent-client-protocol/blob/v1.17.0/LICENSE>).

To check the file, compare `shasum -a 256 schema.json` with the table.
