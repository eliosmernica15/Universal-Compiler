# Repository Audit

## Repository state

- Repository: `eliosmernica15/Universal-Compiler`
- Default branch: `main`
- Initial commit: `09b549c`
- Baseline: repository contained only `README.md`
- Working tree before implementation: clean
- No existing implementation or CI was present

## Initial architecture

UNIVERSAL is implemented as one Cargo workspace and one `universal` executable, with an
experimental compile-time plugin API. CLI and MCP adapters use the same application service
layer. The first release slice is:

1. safe project discovery and manifest evidence;
2. deterministic JSON and terminal commands;
3. versioned TOML architecture specs;
4. read-only MCP analysis/spec-validation services;
5. deterministic project scaffolding;
6. deliberately narrow TypeScript-interface-to-Pydantic and TypeScript-interface-to-Rust DTO conversions, without claiming general semantic source translation.

## Source register

Candidate technologies will be added only after exact commit audit. Initial baseline dependencies
are pinned through `Cargo.lock` and remain subject to `cargo-deny` and `cargo-audit`.

| Candidate | License/boundary |
|---|---|
| clap | MIT OR Apache-2.0; CLI parsing |
| serde/serde_json/toml | MIT OR Apache-2.0; typed JSON/TOML |
| tokio | MIT; job/process orchestration |
| walkdir | MIT OR Apache-2.0; ignored-directory pruning, no symlink following |
| sha2 | MIT OR Apache-2.0; provenance hashes |
| Oxc | Rejected by Unicode-3.0 transitive dependencies (icu/textwrap graph); no allowlist exception |
| Tree-sitter + TypeScript grammar | MIT direct crates; syntax-only frontend; semantic scope/type analysis not implemented |
| Tree-sitter grammars | Not integrated until each grammar is audited |
| rmcp 3.15.0 | Rejected after `cargo-deny` found required `unicode-normalization` / Unicode-3.0 licensing outside the allowlist. A bounded first-party MCP subset is used instead; this deviates from the official-SDK requirement pending an approved dependency path. |
| Motarjim | Reference only until license discrepancy and commit are verified |

## License policy

Only MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause, ISC, 0BSD, and Apache-2.0 WITH LLVM-exception
dependencies are permitted. Unknown or disallowed licenses require owner approval.
