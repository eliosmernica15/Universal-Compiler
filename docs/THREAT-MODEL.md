# Threat model (working document)

Not an independent review. Evidence column names the automated test; "open" means no test yet.

| Threat | Mitigation | Evidence |
|---|---|---|
| Overwriting an existing output directory | New-directory strategy refuses existing destinations; staged publish | `apps/universal-cli/tests/adversarial.rs` |
| Output through a symlinked destination | Existing/linked destination refused | `adversarial.rs` |
| Symlinked source leaking outside files | Linked file content never reaches output | `adversarial.rs` (Unix) |
| Malformed or oversized spec | Strict TOML parse with size bound; no output on failure | `adversarial.rs`, `universal-config/tests/spec_properties.rs` |
| Malformed IR | Strict deserialization + validation | `semantic_ir.rs` property tests, `fuzz/ir_deserializer` |
| Hostile source input crashing frontends | No-panic and determinism properties | `universal-project/tests/frontend_properties.rs` |
| Silent semantic change on convert | Hazards refused, no output published | `apps/universal-cli/tests/behavior.rs` |
| Plugin abuse (timeouts, oversized/malformed replies, escaped paths) | Bounded protocol, host-side validation | `tests/plugin_runtime.rs` |
| MCP self-approval of destructive actions | Local interactive approval only | `tests/mcp_*.rs` |
| Native plugins reading user files/spawning processes | **Not mitigated**: process isolation only, same user, no OS sandbox | open |
| Windows junctions/reparse points, case-folding collisions, TOCTOU | open | open |
| Journal/job-database tampering, cache poisoning | open | open |
| Supply chain | `cargo deny`, `cargo audit` clean on Linux at this commit; CI jobs have not run | `BUILD_PLAN.md` |

Vulnerability reporting: see `SECURITY.md`.
