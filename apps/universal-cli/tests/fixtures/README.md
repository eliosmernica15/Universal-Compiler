# Checked-in test fixtures

All fixtures are original work authored for UNIVERSAL (MIT, same as the
repository) and require no network access. Each directory has its own README
describing intent and expected behavior.

| Family | Directory | Exercised by | Expected |
|---|---|---|---|
| A. TypeScript multi-module | `typescript_multimodule/` | `tests/fixtures.rs` | Python package executes; Rust module compiles |
| B. Python multi-package | `python_multipackage/` | `tests/fixtures.rs` | Rust module tree compiles |
| C. Unsupported semantics | `typescript_unsupported/`, `python_unsupported/` | `tests/fixtures.rs`, `tests/mcp_client.rs` | Structured refusal, no output |
| D. Frontend plugin | `plugin_frontend/` | `tests/plugin_runtime.rs` | Plugin IR consumed by the Rust backend |
| E. Dependency resolver | `plugin_resolver/` | `tests/plugin_runtime.rs` | Mappings appear in plan/result/report; malformed response publishes nothing |
| F. Validator | `plugin_validator/` | `tests/plugin_runtime.rs` | Warnings publish; blocking, downgraded, escaped and malformed responses do not |
| G. Behavioral harness | `behavior_harness/` | `tests/behavior.rs`, `tests/ts_behavior.rs`, `tests/ts_nullable.rs` | Shared Rust helpers: convert through the real CLI, run the source program as an oracle, compile/run the generated target, compare output lines, and assert refusals publish nothing |

`python_module/` is the supported Python input for the independent MCP
acceptance workflow in `tests/mcp_client.rs`.
