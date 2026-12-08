# Vendored JSON Schemas

The Agent Package Specification refers to these published schemas. They are committed byte for byte and read only by tests, with `include_str!`. At run time `pandra-package` checks by hand the constraints they put on what it reads and writes, and the tests below run the schema next to those checks.

| File | Upstream | SHA-256 | Test |
|---|---|---|---|
| `server.schema.2025-12-11.json` | <https://static.modelcontextprotocol.io/schemas/2025-12-11/server.schema.json> | `3fba09590c99f61735d234822279f4223fab9e300c0a81e81c91ab62a4114de0` | `src/mcp/schema.rs`: the method body checks and the `Package` and `RemoteTransport` definitions agree on one table of bodies. |
| `agent-plugins-1.0.0/mcp.schema.json` | <https://agent-plugins.org/schemas/1.0.0/mcp.schema.json> | `6539175bfcdf43085855183e86da40ea94b166547a72b47ae9a0a390516d3acb` | `src/plugin_view/tests.rs`: the `mcp.json` entry check and the `server` definition agree on one table of entries. |
| `agent-plugins-1.0.0/plugin.schema.json` | <https://agent-plugins.org/schemas/1.0.0/plugin.schema.json> | `0a4aad95ce337878ad38802ebf0daa3fde76abe3f65400c86bcbb1ec0b3ab883` | `src/plugin_view/tests.rs`: a generated `plugin.json` is valid. |

To check a file, compare `shasum -a 256 <file>` with the table.
