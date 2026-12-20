# Rust-only implementation policy

All first-party UNIVERSAL application code (CLI, MCP server, compiler pipeline,
frontends, backends, plugin host, transactions, tests) is Rust, in the Cargo workspace.

## Audit (Linux, tracked-file inventory)

- First-party non-Rust programs: none. No tracked `.sh`, `.ps1`, `.js`, `.c`, `.cpp` or `.go` files.
- Non-Rust tracked files are configuration/docs (TOML, JSON, YAML, Markdown) or
  compiler test fixtures (TypeScript/Python inputs), which are data, not product code.
- Third-party native code: the Tree-sitter parsing runtime and the TypeScript/TSX and
  Python grammars are C code compiled by their `-sys`/grammar crates' build scripts.
  They are third-party dependencies, not first-party code, and are not pure Rust.
  Replacing them requires a separate decision record evaluating pure-Rust parsers.
- Test harnesses may invoke installed target toolchains only to validate generated code.

Not yet audited: `unsafe` blocks and the full transitive FFI list (`cargo tree`).
