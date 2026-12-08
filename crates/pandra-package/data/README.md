# Vendored Unicode data

The package path rules of the Agent Package Specification refer to Unicode 16.0.0. These files are committed byte for byte from the Unicode Character Database and compiled into `pandra-package` with `include_str!` by `src/path.rs`.

| File | Upstream | SHA-256 | Used for |
|---|---|---|---|
| `DerivedAge-16.0.0.txt` | <https://www.unicode.org/Public/16.0.0/ucd/DerivedAge.txt> | `60caa81b99a4dfb0bc5d38440d323073e3f356f46f9ca7869da848cd0715408b` | The code points a path may contain: those with an Age. |
| `CaseFolding-16.0.0.txt` | <https://www.unicode.org/Public/16.0.0/ucd/CaseFolding.txt> | `6f1f9c588eb4a5c718d9e8f93b782685e5c7fec872cf05e8e6878053599e09bb` | Default case folding (statuses `C` and `F`), which decides when two paths collide. |

To check a file, compare `shasum -a 256 <file>` with the table. Changing a file changes which packages are valid, so it is a specification change.
