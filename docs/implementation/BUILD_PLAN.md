# Build Plan

## Milestones

1. M0 audit and architecture freeze.
2. M1 workspace and executable.
3. M2 project discovery.
4. M3 terminal/spec workflow.
5. M4 parser foundation.
6. M5 IR and planner.
7. M6 one real vertical conversion pair.
8. M7 transactional output and restore.
9. M8 toolchain/process validation.
10. M9 MCP implementation.
11. M10 plugin API and second vertical slice.
12. M11 incremental/multi-target work.
13. M12 release hardening.

## First vertical slice

Use deterministic scaffold generation for a valid structured architecture specification and
one narrowly defined TypeScript-interface-to-Pydantic DTO conversion. Scaffolding is not an
existing-project translation; the DTO pair is explicitly partial and blocks unsupported syntax.

## Current implementation checkpoint

- M0/M1: audit, architecture decisions, Cargo workspace, CLI executable, pinned dependency lock, and dependency policy checks are present. CLI parsing is first-party rather than clap.
- M2: manifest/extension discovery and evidence are implemented with ignored-directory pruning; JavaScript package-manager declarations/lockfiles and common framework dependencies are detected, Cargo direct/workspace/target dependencies and Python project/Poetry/requirements dependencies are inventoried, declared Cargo/npm/Yarn/pnpm workspace members resolve supported patterns and exclusions, and local Cargo, Poetry, PEP 621 `file:`, and resolvable JavaScript workspace/path dependencies produce bounded project-graph edges. pnpm `packages` parsing supports block and one-line flow scalar lists and rejects unsupported YAML/glob shapes. Malformed supported manifests fail explicitly, and CLI/MCP project-candidate listing is available. General package/module resolution remains.
- M3: spec validation, terminal prompts, a manifest-backed project-root chooser with typed-path fallback, and `init --editor` support the implemented scaffold target combinations; broader target-dimension menus remain.
- M5: versioned scaffold/conversion plan envelope, deterministic plan IDs, and a JSON-serializable versioned semantic IR foundation with spans, modules, declarations, types, expressions, statements, feature metadata, structural validation, and strict deserialization with round-trip tests are implemented. The bounded TypeScript DTO frontend emits validated typed struct IR with source spans, conversion plans include that IR when supported and report explicit gaps otherwise, and the Pydantic/Rust DTO backends consume the same IR. The TypeScript semantic module frontend performs real scope resolution for parameters and locals and resolves named types through same-file declarations and relative imports. General source AST extraction for other languages, type checking, and compatibility lowering remain.
- M4: license-compliant Tree-sitter TypeScript/TSX syntax parsing is implemented; symbol resolution, semantic analysis, scope/type facts, and lowering remain unavailable.
- M6: the narrow TypeScript interface → Pydantic/FastAPI DTO and Rust struct conversions are implemented, planned through semantic IR, and reported. Primitive fields, arrays, optional/nullable properties, same-file references, and uniquely resolved named relative imports to exported interfaces are supported; unresolved/ambiguous/package imports, unsupported syntax, and Rust by-value recursive cycles block, while array-indirected recursion is supported. The semantic module frontend additionally converts exported interfaces, aliases, enums, and typed functions with resolved scopes to Python dataclasses and Rust modules; both generated outputs are executed or compiled by tests. Full project conversion remains unavailable.
- M8: local Rust, C/C++, Swift/Xcode, Java/Kotlin, .NET, Python, JavaScript/TypeScript, npm (including its Windows JavaScript entry point), and Dart command probes plus output inspection are implemented; detection distinguishes missing commands from failed probes, reports grouped human-readable and JSON output, and includes resolved executable paths with bounded SHA-256 fingerprints when available. Xcode is explicitly platform-gated to macOS. Fingerprints do not verify publisher signatures. Flutter is not invoked because a first version check may bootstrap SDK files. Other package managers, installation, and approved build/test execution remain unavailable.
- M8 progress: explicit fixed-command TypeScript, Python syntax, and standalone Rust compile checks are available behind `--allow-execution` and typed confirmation. CLI/MCP output inspection recognizes generated Python DTO modules and Rust DTOs under both backend and shared output paths; generated Rust targets are compiled individually. Application tests, shell/project scripts, and package installation remain unavailable.
- M12 reports: scaffold and DTO outputs include deterministic manifest, diagnostics, provenance, and Markdown report files; build/test statuses remain `not-run` until explicit validation runs.
- M7: scaffold replacement is staged and backup/restore is available behind exact typed confirmations. Replacement and restore publishes are journaled (`.universal-transaction-*.json`), and `recover` can inspect, roll back, or complete interrupted transactions after an explicit confirmation; journals outside their directory or in inconsistent states are left for manual review. In-place source editing and Git worktree transactions remain unavailable.
- M9: the official rmcp 3.15.0 service and bounded stdio transport back the MCP server, with 33 implemented/cataloged tools, read-only discovery by default, static resources, workspace-scoped persisted jobs, approval challenges, preview/retry/dependency-action tools, approval-gated backup restore, and prompts; safe new-output DTO jobs require an explicit process flag. SEP-2663 tasks, progress notifications, and form elicitation are implemented for conversion jobs. Toolchain installation remains unavailable.
- M9 progress: MCP discovery, planning/retrieval, bounded IR summaries, validation, bounded report/diagnostic retrieval, locked SBOM access, static catalogs, workflow prompts, protocol negotiation, stdio doctor, and bounded DTO job start/list/status/result/cancel/retry tools are implemented. Job records are isolated by canonical workspace under the current user's state directory; persisted results and failures are retrievable after restart, interrupted active work is marked recovered, raw conversion TOML is not persisted, and persistence failures are reported. Restore approvals are expiring, action/target-bound and one-time; the MCP interface receives no token and cannot approve. Granting approval requires a local interactive CLI confirmation. SDK tasks/progress notifications, elicitation, external-client acceptance, and toolchain installation remain unavailable.
- M9 progress: SEP-2663 tasks are implemented for conversion jobs (tasks/get, cooperative tasks/cancel, TTL, restart recovery from persisted job records), progress notifications are forwarded when a client supplies a progress token, and form elicitation can collect missing conversion target/output parameters. An independent rmcp client acceptance test covers discovery, analysis, planning, task execution, progress, elicitation, failure, cancellation, and restart recovery.
- M9 parity progress: MCP toolchain detection and project comparison are implemented; destructive write approval remains local-only.
- M9 recovery progress: MCP can list backups and provides static recovery guidance; restore/replace remain local and typed-confirmation-gated.
- M9 contract tests: stdio enforces the full initialize/initialized lifecycle, negotiates a supported protocol version, advertises tools/resources/resource templates/prompts, and tests discovery/calls, invalid-request errors, bounded message/report handling, doctor health checks, Rust DTO compatibility/planning, job polling/recovery, default write denial, and startup-root path confinement.
- M12: project comparison and deterministic scaffold reports are implemented; persistent report history is available through CLI/MCP; output-file reuse, watch mode, and semantic reports remain unavailable.
- M12 production progress: release builds are gated on `cargo-deny` and `cargo-audit`; cross-platform native packaging, SHA-256 checksums, and a lockfile-derived CycloneDX 1.5 SBOM with checksum are configured for Linux, macOS, and Windows artifacts. Release binaries run version, doctor, MCP-doctor, scaffold, output-validation, and history smoke checks; packaging verifies both checksums. The pinned GitHub `actions/attest` action is configured for asset provenance and an SBOM attestation bound to each binary; no tagged release has yet exercised this path. The SBOM is a workspace dependency inventory, not a per-platform binary SBOM. A package registry remains unavailable.
- M11 progress: deterministic source/spec fingerprints plus application version and selected plugin-manifest fingerprints produce cache keys; cached-plan integrity is checked, project comparison reports bounded per-file additions/removals/modifications, and persistent manifest/report history is available through CLI/MCP. DTO extraction uses an in-process LRU keyed by source and frontend-manifest fingerprints, while backend output caching keys on the DTO model and backend manifest; each cache is capped at 64 entries and 16 MiB of serialized/estimated data. Results expose parse and generation hit/miss/bypass status. Incremental per-file parsing and output-file reuse remain unavailable.
- M11 multi-target progress: supported frontend and backend scaffold targets are generated together in one staged publish. Pydantic backend plus Rust shared-target DTO conversion extracts the DTO model once per parse-cache miss and publishes both target outputs with a combined manifest/report; identical backend generation can be reused, while output assembly and publishing run each operation.
- M10 progress: dynamic plugins are installed and run through the process-isolated `universal-plugin-runtime` (bounded JSON protocol over stdio, cleared environment, empty sandbox directory, manifest and path validation, message-size and timeout limits, atomic install/replace/remove with typed confirmations). The fixture plugin is exercised end-to-end by runtime and CLI tests. An experimental compile-time frontend/backend and provider API is exercised by independent integration-test plugins. The `universal-plugin-conformance` crate offers fixture runners for language/framework frontends, target backends, dependency mappers, build providers, and formatter providers; it checks manifests, results, generated paths, and command-plan validity without executing provider commands. CLI and MCP can retrieve individual plugin records.
- M6/M7: deterministic scaffolding, two narrow DTO backends over a source-only interface model, new-directory staging, and typed-confirmation replacement/restore are implemented; general conversion and Git worktree transactions remain.
- M12 documentation: installation, architecture, interactive workflow, toolchain boundaries, plugin status, contribution guidance, and changelog are documented; production release acceptance remains incomplete.
- Baseline verification (2026-12-17, commit `3faf0a5` + Clippy cleanup): `cargo fmt --check`, `cargo check --workspace --all-targets`, `cargo test --workspace` (96 tests), `cargo clippy --workspace --all-targets -- -D warnings`, `cargo deny check`, and `cargo audit` pass locally on Windows with Rust 1.99.1. Remote GitHub Actions runs are blocked by account billing/runner capacity ("job was not started because recent account payments have failed"), not by source failures; logs are unavailable, so local verification is authoritative until the account issue is resolved. No tagged release has run the release workflow.

This checkpoint does not mark the master plan complete. Continue milestone work while clearly
distinguishing implemented partial conversion and protocol subsets from the broader capabilities
that remain unavailable.

The choice and boundaries of the two DTO slices are recorded in
[`0004-bounded-typescript-dto-slices.md`](../architecture/decisions/0004-bounded-typescript-dto-slices.md).

## Major risks

- Oxc is not integrated because its inspected dependency graph includes Unicode-3.0 terms outside the approved allowlist.
- Cross-platform path safety requires explicit tests.
- Semantic conversion cannot be claimed from syntax alone.
- MCP approval must be granted by an interactive local user interface, not by the requesting MCP client; destructive writes beyond backup restore remain unavailable.
