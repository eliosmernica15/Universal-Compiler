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
- M5: versioned scaffold/conversion plan envelope, deterministic plan IDs, and a JSON-serializable versioned semantic IR foundation with spans, modules, declarations, types, expressions, statements, feature metadata, structural validation, and strict deserialization with round-trip tests are implemented. The bounded TypeScript DTO frontend emits validated typed struct IR with source spans, conversion plans include that IR when supported and report explicit gaps otherwise, and the Pydantic/Rust DTO backends consume the same IR. The TypeScript semantic module frontend performs real scope resolution for parameters and locals and resolves named types through same-file declarations and relative imports. General source AST extraction for languages without a frontend, full type checking, and compatibility lowering remain.
- M4: license-compliant Tree-sitter TypeScript/TSX syntax parsing is implemented, and the TypeScript semantic frontend now performs scope resolution, imported-declaration resolution, class/member lowering, and source mapping. Python, JSDoc-typed JavaScript and Go semantic frontends are also implemented (partial). A Rust source frontend is unavailable.
- M6: the narrow TypeScript interface → Pydantic/FastAPI DTO and Rust struct conversions are implemented, planned through semantic IR, and reported. Primitive fields, arrays, optional/nullable properties, same-file references, and uniquely resolved named relative imports to exported interfaces are supported; unresolved/ambiguous/package imports, unsupported syntax, and Rust by-value recursive cycles block, while array-indirected recursion is supported. The semantic module frontend converts exported interfaces, aliases, enums, typed functions with resolved scopes, and classes to Python packages and Rust module trees, preserving directory structure and cross-file imports; generated Python is executed and generated Rust is compiled by tests. Full multi-language project conversion remains unavailable.
- M8: local Rust, C/C++, Swift/Xcode, Java/Kotlin, .NET, Python, JavaScript/TypeScript, npm (including its Windows JavaScript entry point), and Dart command probes plus output inspection are implemented; detection distinguishes missing commands from failed probes, reports grouped human-readable and JSON output, and includes resolved executable paths with bounded SHA-256 fingerprints when available. Xcode is explicitly platform-gated to macOS. Fingerprints do not verify publisher signatures. Flutter is not invoked because a first version check may bootstrap SDK files. Other package managers, installation, and approved build/test execution remain unavailable.
- M8 progress: explicit fixed-command TypeScript, Python syntax, standalone Rust compile and Go build checks are available behind `--allow-execution` and typed confirmation. CLI/MCP output inspection recognizes generated Python DTO modules and Rust DTOs under both backend and shared output paths; generated Rust DTO models are compiled individually. Application tests, shell/project scripts, and package installation remain unavailable.
- M12 reports: scaffold and DTO outputs include deterministic manifest, diagnostics, provenance, and Markdown report files; build/test statuses remain `not-run` until explicit validation runs.
- M7: scaffold replacement is staged and backup/restore is available behind exact typed confirmations. Replacement and restore publishes are journaled (`.universal-transaction-*.json`), and `recover` can inspect, roll back, or complete interrupted transactions after an explicit confirmation; journals outside their directory or in inconsistent states are left for manual review. In-place source editing and Git worktree transactions remain unavailable.
- M9: the official rmcp 3.15.0 service and bounded stdio transport back the MCP server, with 36 implemented/cataloged tools, read-only discovery by default, static resources, workspace-scoped persisted jobs, approval challenges, preview/retry/dependency-action tools, approval-gated backup restore, and prompts; safe new-output DTO jobs require an explicit process flag. SEP-2663 tasks, progress notifications, and form elicitation are implemented for conversion jobs. Toolchain installation remains unavailable.
- M9 progress: MCP discovery, planning/retrieval, bounded IR summaries, validation, bounded report/diagnostic retrieval, locked SBOM access, static catalogs, workflow prompts, protocol negotiation, stdio doctor, and bounded DTO/module job start/list/status/result/cancel/retry tools are implemented. Job records are isolated by canonical workspace under the current user's state directory; persisted results and failures are retrievable after restart, interrupted active work is marked recovered, raw conversion TOML is not persisted, and persistence failures are reported. Restore approvals are expiring, action/target-bound and one-time; the MCP interface receives no token and cannot approve. Granting approval requires a local interactive CLI confirmation. Toolchain installation remains unavailable.
- M9 progress: SEP-2663 tasks are implemented for conversion jobs (tasks/get, cooperative tasks/cancel, TTL, restart recovery from persisted job records), progress notifications are forwarded when a client supplies a progress token, and form elicitation can collect missing conversion target/output parameters. An independent rmcp client acceptance test covers discovery, analysis, planning, task execution, progress, elicitation, failure, cancellation, and restart recovery.
- M9 parity progress: MCP toolchain detection and project comparison are implemented; destructive write approval remains local-only.
- M9 recovery progress: MCP can list backups and provides static recovery guidance; restore/replace remain local and typed-confirmation-gated.
- M9 contract tests: stdio enforces the full initialize/initialized lifecycle, negotiates a supported protocol version, advertises tools/resources/resource templates/prompts, and tests discovery/calls, invalid-request errors, bounded message/report handling, doctor health checks, Rust DTO compatibility/planning, job polling/recovery, default write denial, and startup-root path confinement.
- M12: project comparison and deterministic scaffold reports are implemented; persistent report history is available through CLI/MCP; `watch` mode re-plans on source changes. Output-file reuse was later added in Wave 3b (see the checkpoints below).
- M12 production progress: release builds are gated on `cargo-deny` and `cargo-audit`; cross-platform native packaging, SHA-256 checksums, and a lockfile-derived CycloneDX 1.5 SBOM with checksum are configured for Linux, macOS, and Windows artifacts. Release binaries run version, doctor, MCP-doctor, scaffold, output-validation, and history smoke checks; packaging verifies both checksums. The pinned GitHub `actions/attest` action is configured for asset provenance and an SBOM attestation bound to each binary; no tagged release has yet exercised this path. The SBOM is a workspace dependency inventory, not a per-platform binary SBOM. A package registry remains unavailable.
- M11 progress: deterministic source/spec fingerprints plus application version and selected plugin-manifest fingerprints produce cache keys; cached-plan integrity is checked, project comparison reports bounded per-file additions/removals/modifications, and persistent manifest/report history is available through CLI/MCP. DTO extraction uses an in-process LRU keyed by source and frontend-manifest fingerprints, while backend output caching keys on the DTO model and backend manifest; each cache is capped at 64 entries and 16 MiB of serialized/estimated data. The semantic module IR is cached by source fingerprint and frontend version with a bounded 32-entry/32 MiB LRU, and parse/generation results expose hit/miss/bypass status. TypeScript file parsing and independent module target generation run on bounded scoped threads while preserving deterministic output order; a determinism test compares published output fingerprints and proves cache state never changes published content. `watch` re-plans on fingerprint changes (`--once` for one cycle). Output-file reuse was later added in Wave 3b (see below).
- M11 multi-target progress: supported frontend and backend scaffold targets are generated together in one staged publish. Pydantic backend plus Rust shared-target DTO conversion extracts the DTO model once per parse-cache miss and publishes both target outputs with a combined manifest/report; identical backend generation can be reused, while output assembly and publishing run each operation.
- M10 progress: dynamic plugins are installed and run through the process-isolated `universal-plugin-runtime` (bounded JSON protocol over stdio, cleared environment, empty sandbox directory, manifest and path validation, message-size and timeout limits, atomic install/replace/remove with typed confirmations). The fixture plugin is exercised end-to-end by runtime and CLI tests. An experimental compile-time frontend/backend and provider API is exercised by independent integration-test plugins. The `universal-plugin-conformance` crate offers fixture runners for language/framework frontends, target backends, dependency mappers, build providers, and formatter providers; it checks manifests, results, generated paths, and command-plan validity without executing provider commands. CLI and MCP can retrieve individual plugin records.
- M6/M7: deterministic scaffolding, two narrow DTO backends over a source-only interface model, new-directory staging, and typed-confirmation replacement/restore are implemented; general conversion and Git worktree transactions remain.
- M12 documentation: installation, architecture, interactive workflow, toolchain boundaries, plugin status, contribution guidance, and changelog are documented; production release acceptance remains incomplete.
- Baseline verification (2026-12-17, commit `3faf0a5` + Clippy cleanup): `cargo fmt --check`, `cargo check --workspace --all-targets`, `cargo test --workspace` (96 tests), `cargo clippy --workspace --all-targets -- -D warnings`, `cargo deny check`, and `cargo audit` pass locally on Windows with Rust 1.99.1. Remote GitHub Actions runs are blocked by account billing/runner capacity ("job was not started because recent account payments have failed"), not by source failures; logs are unavailable, so local verification is authoritative until the account issue is resolved. No tagged release has run the release workflow.

## Second development phase checkpoint (2026-12-18)

Status by required area:

- Semantic IR completeness: IN PROGRESS. Classes with fields, methods, constructors, visibility, inheritance and implements are represented; async functions and `await`; try/catch/finally and throw; switch cases; array/object literals, `new`, conditional expressions, lambdas; union/intersection/generic types; unary/index expressions; assignment; C-style and for-each loops; break/continue. Every node has serialization, strict deserialization, structural validation, source spans, and round-trip tests. Still missing: generic type parameters and constraints on declarations, trait/interface declarations as first-class nodes, pattern matching beyond literal switch cases, and map/set-specific collection nodes.
- TypeScript frontend: IN PROGRESS. Multi-file parsing with scope resolution for parameters, locals, catch bindings, for-of bindings, lambda parameters and `this`; imported named types and functions resolve across relative imports; unsupported constructs report file, line, column and reason. Classes, async/await, try/catch, switch, array/object literals, arrows, `new`, conditionals, indexing and assignment are lowered. Class inheritance is resolved but only Python preserves it.
- Python backend: IN PROGRESS. Classes with constructor parameter properties, methods, inheritance ordering and `this`→`self`; dataclasses; enums; aliases; typed functions; async def/await; try/except/finally/raise; switch as an if/elif chain when there is no fallthrough; list/dict literals; lambdas; conditionals; multi-file package output with relative imports. Generated output is executed by tests.
- Rust backend: IN PROGRESS. Structs, enums, aliases, functions, async functions, classes as structs plus `impl` with `new` and methods, `&self` methods, `&mut`-free assignment to locals, switch as if/else chains, `vec![]`, closures, conditionals, multi-file module trees with `lib.rs` and cross-module `use`. Exceptions are explicitly unsupported because Rust has no exception semantics; `try`/`throw` block. Generated output is compiled by tests.
- Project-level conversion: IMPLEMENTED for the TypeScript module path. Directory structure is preserved; cross-file symbol resolution, per-module import generation, package/module trees, deterministic ordering, and per-file diagnostics are implemented. Dependency mapping is an explicit table exposed in the wizard. Cycle detection is limited to class inheritance ordering.
- Dynamic plugin integration: IMPLEMENTED for backend extension points. A plugin target (`framework = "plugin:<id>"`) dispatches through the process-isolated runtime; manifests, capabilities, timeouts, path validation and structured errors are enforced. Frontend, dependency-resolver and validator extension points are defined in the protocol design but not yet dispatched by the pipeline.
- MCP usability: IMPLEMENTED for the existing tool set, including tasks, progress, elicitation, external-client acceptance, and workspace-scoped authorization (`.universal/authorization.toml`) that can enable new-output conversion and confine it to named output roots. The MCP client still cannot approve destructive operations.
- Testing: IN PROGRESS. 135 tests pass locally, including behavior-based Python execution, Rust compilation, MCP external-client flows, plugin subprocess flows, multi-file project conversion, recovery, and IR property tests. Fuzzing, dedicated benchmarks, and larger realistic application fixtures remain.
- Documentation/delivery: IN PROGRESS. This checkpoint and the support matrix are updated; Windows checks pass locally; GitHub Actions remains blocked by account billing and no tagged release has run.

## Phase 3 checkpoint (2026-12-18)

Starting commit `c319b32`; 135 tests reproduced at the start (31 suites, all passing locally).

- Semantic IR: IMPLEMENTED additions for map and set type references (`Map`/`Set`) with serialization, strict deserialization, validation and round-trip coverage; classes, async functions, exceptions, switch, collections, unions, generics, loops, assignment, unary/index expressions already present from the prior phase. Generic declaration parameters and constraints, first-class interface/trait declarations, and pattern matching beyond literal switch cases remain NOT STARTED.
- TypeScript correctness: IMPLEMENTED refusals for array/collection truthiness conditions, switch fallthrough, and Rust field mutation through `&self`; member assignment now reaches the backends; dangling class inheritance order and dataclass inheritance gaps are blocked. Rust async functions are now refused because no runtime is generated. Verified by regression tests that assert no output is published on failure.
- Python semantic frontend: IMPLEMENTED (`tree-sitter-python`, MIT, parsed in-process). Supports modules/packages, relative and resolvable absolute imports, typed functions, classes with annotated fields, `__init__` (pure `self.x = x` initialization folded into fields), instance methods, `@dataclass`, `Enum` classes with `auto()`, `if`/`elif`/`else`, `while`, `for ... in`, `break`, `continue`, `return`, `raise`, single `try/except/finally`, typed locals, annotated module constants, and expressions over primitives, strings, lists, string-keyed dicts, optionals, unions and named types. Dynamic constructs are rejected with file/line/column diagnostics.
- Python → Rust conversion: IMPLEMENTED for the shared IR subset. A Python fixture class plus function converts to a Rust module; the Python source and the generated Rust are both executed with equivalent assertions. Inheritance, exceptions, async, untyped/dynamic code and unknown builtins are refused.
- Plugin extension points: PARTIAL. Backend dispatch through `plugin:<id>` remains implemented; frontend, dependency-resolver and validator dispatch are NOT STARTED in this phase.
- MCP: the existing task/progress/elicitation/authorization features are preserved; a dedicated Python workflow acceptance test was NOT added in this phase.
- Fixtures, benchmarks, fuzzing: NOT STARTED beyond the existing tests and the IR property test.
- Verification: `cargo fmt --check`, `cargo check --workspace --all-targets`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (139 tests, 31 suites), `cargo deny check`, and `cargo audit` pass locally on Windows. Remote CI remains BLOCKED by the GitHub account billing/runner limitation.

## Phase 4 handoff (checkpoint `88c30dc`, functional checkpoint `8d45b88`)

Phase 4 resumed at `88c30dc`. Completed in the resumed session: dynamic frontend plugin
dispatch (IMPLEMENTED, TESTED). `ExternalFrontend` is injected into the module conversion
pipeline; the CLI option `--frontend-plugin <id>` spawns an installed `language_frontend` plugin
through the process-isolated runtime, sends bounded project sources to `frontend.parse`, validates
the returned IR structurally and checks every module/span source reference against the input files,
then runs the normal backend generation and transactional publication. The fixture plugin returns
a real semantic IR consumed by the Rust module backend, proven by an end-to-end CLI test that
contains `FixtureModel` in the published output. Baseline confirmed at the start: 139 tests,
31 suites, fmt and Clippy clean. Final local state: 139 tests, 31 suites, Clippy clean.

Remaining Phase 4 work, in priority order, with nothing marked complete:

1. Dependency-resolver plugin dispatch: NOT STARTED. Protocol method returning validated
   source-to-target mappings with versions, compatibility and conflicts; wire into the wizard and
   reports; fixture plugin with an end-to-end test.
2. Validator plugin dispatch: NOT STARTED. Read-only staged-output access, structured diagnostics,
   blocking errors that prevent publication; fixture validator that blocks a deliberately invalid
   output.
3. MCP Python workflow acceptance test: NOT STARTED. An independent rmcp client must drive
   Python analysis, planning, task start/progress/result, diagnostics, cancellation, restart
   recovery and authorization boundaries.
4. Checked-in realistic multi-file fixture projects A–F: NOT STARTED. Existing tests build
   temporary fixtures inline instead.
5. Semantic-difference audit suites for Python→Rust (integer width, floor division/remainder,
   truthiness of `and`/`or`, collection ordering/aliasing, string indexing) and TypeScript→Python/
   Rust: IN PROGRESS. Current code refuses array truthiness, switch fallthrough, Rust field
   mutation, Rust async, and ambiguous dataclass inheritance; the full audit remains.
6. IR completion (generic declaration parameters/constraints, interface/trait declarations,
   map/set expressions), plugin developer specification, fuzzing and benchmarks: NOT STARTED.

Verification of any completed item must run the full local suite (`cargo fmt --check`,
`cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`,
`cargo deny check`, `cargo audit`) on Windows. Linux/macOS verification remains BLOCKED.

## Master completion plan handoff (2026-12-18, from `465e1ab`)

The owner supplied `UNIVERSAL_MASTER_COMPLETION_AND_MAIN_MERGE_PLAN.md` (Phases 0–14: repository
reconciliation, dependency-resolver dispatch, validator dispatch and publication gating, plugin
platform and developer spec, independent MCP Python acceptance, checked-in fixtures A–F,
semantic preservation audit, IR completion, property/fuzz/benchmark work, CLI/product audit,
security and transaction audit, cross-platform CI, release engineering, PR and authorized merge,
post-merge verification).

State at this handoff: the plan has been read; no phase of it has been started. HEAD `465e1ab` is
clean and pushed. Next exact task: Phase 0 of that plan — fetch origin, record
`git status --short --branch`, `git rev-parse HEAD`, `git rev-parse origin/implementation/productionization`
and the decorated log; correct the stale checkpoint references above to `465e1ab`; reproduce the
139-test baseline; then begin Phase 1 (dependency-resolver plugin dispatch) by adding a
`DependencyResolver` extension contract in `universal-application`, a `dependency.resolve` protocol
method in `universal-plugin-runtime`, fixture resolver responses in
`crates/universal-plugin-runtime/src/bin/universal-plugin-fixture.rs`, CLI dispatch in
`apps/universal-cli/src/main.rs`, and an end-to-end plan assertion.

Do not merge into `main` without explicit owner authorization. Remote CI remains BLOCKED by the
GitHub account billing/runner limitation as last observed.

This checkpoint does not mark the master plan complete. Continue milestone work while clearly
distinguishing implemented partial conversion and protocol subsets from the broader capabilities
that remain unavailable.

The choice and boundaries of the two DTO slices are recorded in
[`0004-bounded-typescript-dto-slices.md`](../architecture/decisions/0004-bounded-typescript-dto-slices.md).

## Master completion plan execution (2026-12-18)

Starting state: `d0ff9ac` (documentation handoff commit on top of the verified code checkpoint
`465e1ab`), clean tree, `implementation/productionization` 34 commits ahead of and 0 behind
`origin/main`. Windows toolchain Rust 1.99.1. Baseline reproduced before changes: fmt/check
clean, 139 tests in 31 suites, Clippy clean, `cargo deny` and `cargo audit` clean.

### Phase 0 - repository reconciliation: COMPLETE

- Fetched origin and recorded branch, HEAD, origin HEAD and the decorated log.
- Confirmed the working tree was clean and no user work was overwritten.
- Corrected this file's current checkpoint: the master handoff was written at `465e1ab`; HEAD
  advanced to `d0ff9ac` only by that handoff documentation commit.
- Reproduced the 139-test baseline.

### Phase 1 - dependency-resolver plugin dispatch: IMPLEMENTED, TESTED

- `universal-core::DependencyMapping` is now a typed, serialized contract with source/target
  versions, status, resolution, note and provenance; `CompilerPlan` carries
  `dependency_mappings` as an additive plan field.
- `universal-application::dependency_resolver` defines `ExternalDependencyResolver`, the
  versioned `dependency.resolve` request (`protocol_version = 1`, bounded sorted dependency
  metadata), and strict host validation of responses: protocol version, plugin identity,
  ecosystems, source references, duplicates, status vocabulary, target presence, package
  identity charset/length, version-constraint charset/length, bounded mapping count and
  rationale. Provenance is assigned by the host, not trusted from the plugin.
- Accepted mappings merge over the built-in table deterministically; disagreement with a
  concrete built-in target produces a `dependency-mapping-conflict` warning. Unavailable
  mappings produce `dependency-unavailable` warnings.
- Pipeline: `create_plan_with_dependency_resolver` includes mappings and diagnostics in the
  plan and resolver identity in the deterministic plan ID. Module conversion
  (`ModulePluginSet`) runs resolution before staging and writes mappings to the result,
  `universal.manifest.json`, `provenance.json`, `diagnostics.json` and `universal-report.md`;
  resolver identity and mappings participate in the config fingerprint.
- CLI: `--dependency-plugin <id>` on `plan` and `convert`, plus an optional resolver prompt in
  the interactive wizard for module targets. DTO conversion rejects the flag explicitly
  because it publishes no dependency plan.
- Fixture: `universal-plugin-fixture` implements `dependency.resolve`, including valid,
  unavailable, duplicate/conflicting and malformed responses.
- Tests added: host-validation/merge tests (including oversized responses), two
  module-conversion tests (mapping publication; malformed response publishes nothing), one
  plan test (identity, mappings, conflict diagnostics, determinism), and CLI end-to-end
  assertions for `plan` and `convert` (accepted mappings in JSON/report; malformed response
  exits 3 without output).
- Verification: full workspace suite green locally (150 tests, 31 suites), fmt, check,
  Clippy, `cargo deny check` and `cargo audit` clean.

### Phase 2 - validator plugin dispatch and publication gating: IMPLEMENTED, TESTED

- `universal-plugin-runtime` accepts the new `validator` plugin kind; manifests still require
  `filesystem = "none"` and no network/process permissions.
- `universal-application::validator` defines `ExternalValidator`, a versioned
  `validator.validate` request carrying bounded read-only staged content (512 files, 1 MiB per
  file, 8 MiB total, UTF-8 only), and strict host validation: protocol version, plugin identity,
  status vocabulary, staged-relative paths, severity/code/message vocabulary, zero line/column
  rejection, at most 256 diagnostics, and deterministic finding order.
- Publication policy belongs to the host: `status = failed`, `error` severity, or
  `blocks_publication = true` blocks, so a plugin cannot downgrade an error. Permitted
  warnings are published and recorded in the result, manifest, provenance, diagnostics and
  report. A blocked conversion creates no destination and the staging guard removes all files.
- CLI: `--validator-plugin <id>` on `convert` plus an optional validator prompt in the module
  wizard. The fixture plugin implements `validator.validate` with valid, warning, blocking,
  downgraded-error, path-escape and malformed responses.
- Tests added: 8 validator contract/policy/bounds tests, 3 module-conversion tests (warning
  publication, blocking cleanup, downgrade/escape/malformed refusal), and CLI end-to-end
  assertions (valid publishes, warning is reported, invalid and malformed exit 3 with no
  output).
- Verification: full workspace suite green locally (161 tests, 31 suites), fmt, check, Clippy,
  `cargo deny check` and `cargo audit` clean.

### Phase 3 - plugin platform completion and developer specification: PARTIAL

- Added `docs/PLUGIN-DEVELOPMENT.md`: dynamic bundle/manifest reference, wire-protocol
  framing and lifecycle, method schemas for `frontend.parse`, `backend.generate`,
  `dependency.resolve`, `validator.validate`, `conformance.run` and `manifest`, host
  validation rules, compile-time API examples, conformance runner usage, a kind-status
  matrix, security model, compatibility policy and troubleshooting.
- The kind-status matrix separates runtime-dispatched kinds (language frontend, target
  backend, dependency mapper, validator) from compile-time/conformance-only kinds
  (framework frontend, build provider, formatter provider). No kind is claimed as
  integrated when only its manifest is accepted.
- Frontend dispatch remains covered by the end-to-end CLI plugin test alongside the new
  resolver and validator paths.
- Gaps: a compile-time validator trait, runtime dispatch for framework/build/formatter
  providers, and an external developer package outside this repository are NOT STARTED.

### Phase 4 - independent MCP Python-to-Rust acceptance: IMPLEMENTED, TESTED

- Added an independent rmcp client acceptance test over the real stdio transport
  (`apps/universal-cli/tests/mcp_client.rs`) that: negotiates capabilities and discovers
  tools/resources/prompts; discovers the Python-to-Rust pair; analyzes a checked-in Python
  fixture; requests compatibility; creates and retrieves a plan; starts a SEP-2663 conversion
  task with a progress token; polls it to completion; asserts progress notifications; retrieves
  the manifest/diagnostics/provenance/report; compiles the generated Rust with `rustc`;
  verifies an unsupported Python source is refused with no output; exercises safe
  cancellation; verifies output-root confinement and startup-root path denial; proves an MCP
  client cannot approve its own restore challenge; rejects malformed requests; and recovers the
  completed task after a server restart.
- Added checked-in fixtures `apps/universal-cli/tests/fixtures/python_module` (supported) and
  `python_unsupported` (structured refusal), each with a README and expected behavior.
- Product consistency fixes found by the acceptance workflow: `compatibility` now reports the
  Python-to-Rust module subset, and MCP capability/target catalogs list the Python pair and
  mark semantic conversion as partial instead of absent.
- Remaining fixture families A, B, C (broader), D, E and F are still Phase 5 work.

### Phase 5 - checked-in real-world fixtures: IMPLEMENTED for A-F

- `apps/universal-cli/tests/fixtures/` now contains an indexed, documented set:
  A `typescript_multimodule` (multi-file relative imports, interfaces, enum, typed
  functions, control flow; Python target executed, Rust target compiled),
  B `python_multipackage` (package modules, relative imports, dataclass, enum, typed
  functions, loops; Rust target compiled), C `typescript_unsupported` and
  `python_unsupported` (structured refusal, no output), D `plugin_frontend` (fixture
  process returns real IR consumed by a backend), E `plugin_resolver` (valid mapping plus
  malformed response), and F `plugin_validator` (plain/warn/invalid/malformed/downgrade/
  escape).
- Every fixture has a README with intent and expected behavior and is exercised by an
  automated test asserting observable output, not file existence.
- Gaps: the fixtures are small and focused rather than large "real-world" applications,
  and provider plugin kinds still have no runtime fixtures.
- Verification: full workspace suite green locally (165 tests, 32 suites), fmt, check and
  Clippy clean; no dependency change since the previous `cargo deny`/`cargo audit` runs.

### Phase 6 - semantic preservation audit: PARTIAL

- Added `docs/SEMANTIC-COMPATIBILITY.md`: a per-construct table for TS-Py, TS-Rs and
  Py-Rs (plus DTO slices), classified as preserved with behavior evidence, documented
  restriction, explicitly rejected, or not implemented. Unproven cases are not promoted.
- Empirical probes found several cases where the Rust backend published uncompilable or
  unfaithful code. It now refuses: indexing (numeric indices are not `usize`; `String`
  indexing has no faithful equivalent), `&&`/`||` (Rust is boolean-only while
  Python/TypeScript return operands), literal zero divisors (Python raises; Rust returns
  infinity), non-`Copy` let-bindings from an identifier (Rust moves where
  Python/TypeScript alias), non-boolean conditions (numeric/collection truthiness differs
  between Python and JavaScript), and integer literals outside `i64`. Proven boolean
  conditions still convert. `Option` equality and optional returns now lower to
  `is_none()`/`is_some()` and `None`/`Some(..)`; regression tests assert refusals publish
  nothing and that the accepted cases compile with `rustc`.
- Remaining: full audit suites for every advertised subset, fixes or refusals for
  map iteration order, Python-target aliasing/truthiness, integer precision/overflow,
  and minimized regressions for every newly discovered semantic bug.
- Verification: full workspace suite green locally (168 tests, 32 suites), fmt, check and
  Clippy clean; no dependency change since the last green `cargo deny`/`cargo audit`.
- Next exact task: Phase 7 IR review - evaluate generic declaration parameters and
  constraints, first-class interface/trait declarations, pattern matching beyond literal
  switch cases, map/set expressions, ownership/mutability semantics and complete source
  mapping against actual frontend/backend needs; for each required node add versioned
  serialization, strict deserialization, structural validation, source spans, stable
  diagnostics, round-trip/property tests, frontend lowering and backend support or an
  explicit unsupported status, and document why non-required features are deferred.

Remaining master-plan phases (7-14) were NOT STARTED at this checkpoint: IR completion,
fuzzing/benchmarks, CLI audit, security/transaction audit, cross-platform CI,
release engineering, PR/main merge (requires explicit owner authorization) and post-merge
verification. See the progress board at the end of this file for current states.

## Major risks

- Oxc is not integrated because its inspected dependency graph includes Unicode-3.0 terms outside the approved allowlist.
- Cross-platform path safety requires explicit tests.
- Semantic conversion cannot be claimed from syntax alone.
- MCP approval must be granted by an interactive local user interface, not by the requesting MCP client; destructive writes beyond backup restore remain unavailable.

## Checkpoint: Linux baseline (Rust 1.97.0)

- `cargo fmt --check`, `cargo clippy --workspace --all-targets --locked -D warnings` and
  `cargo test --workspace --locked` pass on Linux: 165 tests, 32 suites (2 Windows-only npm
  tests are cfg-gated). Fixed a Linux-only dead-code Clippy failure (`npm_cli_script`).
- Phase A: Rust-only audit recorded in `docs/RUST-ONLY-IMPLEMENTATION.md`.
- Not done / unverified: `cargo deny`/`cargo audit` at this HEAD, GitHub Actions status, Phases B–R
  (semantic behavior harness, fuzzing, sandboxing, release artifacts, security review). Their status is unchanged.

## Checkpoint: supply chain, CI diagnosis, docs (Linux, 2026-12-20)

- `cargo deny check`: advisories, bans, licenses, sources ok (one warning: unused `ISC` allowance in `deny.toml`).
- `cargo audit` (advisory DB, 1667 advisories, 157 crates): exit 0, no vulnerabilities.
- `cargo build --release --locked`: ok; `universal --version`, `doctor`, `languages` run.
- CI (runs 50696397718 and 50696392301, plus earlier): every job (supply-chain, ubuntu, macOS, windows)
  concludes `failure` with 0 steps and no runner assigned, so jobs never start. Source/test failures
  are ruled out for these runs; the cause (likely Actions billing/runner availability or repository
  Actions settings) cannot be confirmed from the API. Owner action: check Settings → Actions and billing.
  Linux/macOS/Windows remote results remain UNVERIFIED.
- `docs/ARCHITECTURE.md` reconciled with the current implementation.

## Still not done at the 2026-12-20 checkpoint (historical; superseded by the current board below)

Phases B (behavioral equivalence harness), C (IR gaps), D (more frontends), E (project conversion breadth),
F (WASI sandbox, provider kinds), G–K (MCP parity, incremental output reuse, benchmarks), L (fuzzing/property tests),
M (independent security review), N–O (green CI, release artifacts/attestation), Q–R (reviewed PR, post-merge verification).

## Checkpoint: verification infrastructure (Linux, Rust 1.97.0, 2026-12-21)

Added and passing (179 tests, 37 suites; fmt, Clippy `-D warnings`, deny, audit clean):

- **Phase B (partial):** `tests/behavior.rs` runs Python source (real `python3`) against the generated Rust
  (compiled with `rustc`) and compares stdout across 15 cases (loops, recursion, int arithmetic, strings);
  `%`, `//`, operand-returning `and` and truthiness are verified to be refused with nothing published.
  Still OPEN: integer overflow (Python bigint vs `i64`) is documented, not preserved; TS→Rust/Python
  have executable/compile evidence only (`tests/fixtures.rs`), not a comparison harness.
- **Phases C/L (partial):** proptest properties for frontends (no panic, deterministic, valid IR + round trip),
  spec TOML parsing, plus existing IR property tests. `fuzz/` holds cargo-fuzz targets that were NOT run
  (need nightly + Unix).
- **Phase M (partial):** `tests/adversarial.rs` and `docs/THREAT-MODEL.md`. Plugin OS sandboxing, Windows
  reparse-point/case-folding tests, journal/cache tampering remain OPEN.
- **Phase K (partial):** `tests/determinism.rs` asserts byte-identical repeated conversions. No statistical benchmarks.
- **Phase N (partial):** CI workflow now has least-privilege permissions, concurrency and `--locked`.
  Third-party actions are not SHA-pinned (could not be resolved from this environment); CI jobs still do not start.

OPEN (no implementation yet): generic/trait/pattern IR nodes, further frontends (JavaScript, Go, …),
framework/build/formatter provider dispatch, WASI sandbox, toolchain/dependency installation, incremental
output reuse, release artifacts/attestation, independent security review, reviewed PR and post-merge verification.

## Checkpoint: checked integer arithmetic; known flake (2026-12-21)

- Generated Rust `+ - *` now go through a private per-module checked adapter (`numeric`), so integer overflow
  panics with `integer overflow …` instead of wrapping; verified by `tests/behavior.rs`.
- FIXED: the `mcp_stdio` flake was a test race (stdin closed before responses were read). Tests now wait for the expected
  response count before closing stdin (`finish()` helper); 0 failures in 6 full-workspace runs under 4-core CPU load.

## Checkpoint: TypeScript behavior oracle (2026-12-21)

- `apps/universal-cli/tests/ts_behavior.rs`: TypeScript run by Node (type stripping) vs generated Python (real interpreter)
  vs generated Rust (rustc) on 14 cases (loops, recursion, float arithmetic, string concat, branching): all agree.
  The test skips if `node` is absent. Scope is the fixture's supported subset only; TS truthiness/loose equality etc.
  remain covered only by refusal tests (`typescript_unsupported`).
- Phase B status: Python→Rust and TS→{Python,Rust} have executable behavior evidence for their fixture subsets; Python→Rust
  overflow fails loudly; no behavior harness yet for classes/enums/async/collections.

## Checkpoint: stateful classes (2026-12-21)

- Rust backend: methods that assign fields now take `&mut self` (previously refused). Verified by
  `tests/behavior.rs::python_class_state_mutation_matches_in_rust` (Python vs compiled Rust, 7 observations).
- BUG FIXED (found by that test): Python frontend declared a field twice when it was both annotated and assigned in
  `__init__`; generated Rust failed to compile (`E0124`). Duplicate derived fields are now skipped.
- Known limits: Python constructor *calls* inside converted functions are still refused (`unresolved function`);
  aliasing of mutable objects (Python reference semantics vs Rust ownership) has no equivalence evidence.

## Checkpoint: Python constructor and method calls (2026-12-21)

- Python frontend lowers `ClassName(args)` to IR `New` (enums excluded) and `receiver.method(args)` to a member call,
  only when the receiver is a variable typed as a user class. Calls on builtins (`s.upper()`, `xs.append()`) are refused.
- Rust backend declares class-typed locals `let mut` so `&mut self` calls compile.
- Evidence: `tests/behavior.rs::python_class_state_mutation_matches_in_rust` now also compares `make_and_bump`/`describe_after`
  (construct + mutate + observe) against Python; `python_hazards_are_refused_and_publish_nothing` covers `s.upper()`.
- Known limits: arity/keyword args are only checked by the generated Rust compiler, not the frontend; passing a class
  instance by value moves it in Rust (a later use fails to compile rather than aliasing); no enum behavior test yet.

## Checkpoint: enum member references (2026-12-21)

- Python and TypeScript frontends resolve `Enum.Member` to an IR member access on the enum type; Python and Rust
  backends render `Enum.Member` / `Enum::Member` (previously "unresolved identifier" refusals).
- Evidence: `tests/behavior.rs::python_enum_dispatch_matches_in_rust` (Python vs Rust) and the extended
  `tests/ts_behavior.rs` (Node with `--experimental-transform-types` vs generated Python vs generated Rust, now 17 cases).
- Limits: only payload-free enums; enum value semantics (`Color.RED.value`, iteration, int-valued TS enums used as numbers) are not modeled.

## Checkpoint: Python `list[T]` (2026-12-21)

- BUG FIXED: the Python frontend rejected every `list[int]`-style annotation (`generic_type` node from the current
  tree-sitter-python grammar was unhandled), so list-typed Python never converted. `list/set/dict[...]` annotations now lower.
- Evidence: `tests/behavior.rs::python_list_iteration_matches_in_rust` (iteration, accumulation, list literal, strings) vs Python;
  `xs[0]` is still refused (negative/out-of-range index semantics differ) and covered by the hazard test.
- Limits: no list mutation (`append`), slicing, comprehensions; list parameters move into Rust callees.

## Checkpoint: generic function declarations (IR, Phase C slice) (2026-12-21)

- IR: `FunctionDeclaration.type_parameters` (`TypeParameter {id,name,span}`), additive and emitted only when non-empty, so
  existing IR bytes are unchanged; strict deserialization updated; validator registers parameter IDs (uniqueness +
  type-reference resolution); supported-feature list gains `generic-functions`.
- TypeScript frontend lowers `function f<A, B>(...)`; constraints (`extends`) and defaults are refused. Backends: Rust `fn f<T>`,
  Python `TypeVar`.
- Evidence: `ts_behavior.rs` (identity on number and string vs Node), IR round trip + tamper-detection test in
  `universal-project/tests/frontend_properties.rs`.
- Known weakness: type-parameter IDs are validated globally, not scoped to their function. Interfaces/traits as first-class
  IR declarations, constraints, generic classes, pattern matching and ownership metadata are NOT implemented.

## Checkpoint: scoped type parameters; first benchmarks (2026-12-21)

- Validator: a generic function's type parameters are now visible only inside that function (cross-function references
  produce `invalid_type_reference`); test `type_parameter_is_not_visible_outside_its_function`. This closes the weakness noted above.
- `docs/BENCHMARKS.md`: std-only benchmark of frontends and IR validate/serialize/deserialize with environment metadata.
  Finding: IR serialization (~70 ms / 100 modules) is far slower than parsing (~9 ms).
- Phase K remains PARTIAL: no backend/transaction/plugin/cache benchmarks, no stored baseline gate.

## Checkpoint: async TypeScript → Python (2026-12-21)

- TS frontend: `async function f(): Promise<T>` is modeled as an async function returning `T` (previously refused as
  "unresolved TypeScript type Promise"). Python backend emits `async def`/`await`.
- Evidence: `tests/ts_async.rs` — Node vs Python `asyncio` on 5 awaited calls (single-task, sequential awaits only);
  Rust target refuses with no output published.
- Not modeled: concurrency (`Promise.all`), rejection/exception propagation, event-loop ordering, Python `async def` as a source.
- IR serialization speed was investigated and deliberately NOT changed: ~735 KB for 100 small modules in ~46 ms is allocation-bound
  by the `serde_json::Value` tree; a streaming rewrite must preserve sorted key order (fingerprints depend on it).

## Checkpoint: conversion performance (2026-12-21)

- Profiling found the module-IR cache serialized the entire IR to JSON on every miss only to measure its size; replaced by a source-size
  estimate. End-to-end Python→Rust conversion of 200 modules: ~0.25 s → ~0.075 s. See `docs/BENCHMARKS.md` (method, flat remaining profile).
- Phase K remains PARTIAL: no stored baseline/regression gate, no backend/transaction/plugin benchmarks, no incremental output reuse.

## Checkpoint: interfaces as first-class IR declarations (2026-12-21)

- IR: `DeclarationKind::Interface { extends, members }` (bodiless methods only); strict JSON read/write, validator
  (`invalid_interface_member`, dangling `extends`). Data-only interfaces remain `Type` structs; mixed interfaces are refused.
- TS frontend: interface method signatures; NEW `receiver.method(args)` calls (receiver must be a variable or `this` typed as a user
  class/interface; builtin methods still refused).
- Backends: Python `Protocol`; Rust `trait` + `impl Trait for Type`, trait-typed parameters as `impl Trait`.
- Evidence: Node vs generated Python vs generated Rust agree on `run(3|0|2.5)` (`ts_behavior.rs`); IR round-trip/tamper/refusal tests.
- Interface `extends` now supported end to end (Rust emits supertraits and `impl` for each, behavior-tested); extending a non-interface is refused by both backends.
- Still open: generic interfaces/classes, Python `Protocol` as a source,
  `dyn Trait` for interface-typed fields.

## Checkpoint: generic classes + Rust ownership/string fixes (2026-12-22)

- IR: `ClassDeclaration.type_parameters` (optional in JSON, scoped to the class, validator-checked). TS frontend lowers unconstrained
  class generics; generic methods and constraints are refused. `receiver.method()` accepts `Box<T>` receivers.
- Backends: Python `Generic[T]`; Rust `struct Box<T>` / `impl<T: Clone>`.
- FOUND AND FIXED (pre-existing, not generics-related): Rust codegen emitted `numeric::add(a, b)` for `String + String` when neither
  operand was a literal (rustc rejects), returned non-Copy fields out of `&self` (E0507), and passed `String` variables by value
  then reused them (E0382). Now: string-typed ids/fields tracked, `+` on strings becomes `format!`, `self.<non-Copy field>` reads are
  cloned when moved, string variable arguments are cloned. Class/Vec arguments are deliberately NOT cloned (it would break aliasing).
- Lesson recorded: Rust output is only trustworthy where the three-way behavior test compiles it; ownership analysis is still
  heuristic (no real borrow/move analysis). Reusing a moved non-String, non-Copy value (e.g. a class instance passed by value then used)
  can still produce rustc errors.

## Checkpoint: use-after-move analysis for the Rust backend (2026-12-22)

- New `move_check.rs`: source-order analysis (loops run twice, `if` branches merged, returning/throwing branches discarded, `let`/assignment
  revive). A non-`Copy`, non-String identifier passed as a call/`new`/array argument is moved; any later use makes conversion fail with
  a clear message and nothing published. Strings are cloned instead (see previous checkpoint).
- Evidence: `tests/ownership.rs` (reuse after move, reuse in loop refused; early return / fresh-per-iteration / reassignment compiled with rustc).
- Limits: still no borrow checking (`&mut` aliasing), no field-level moves, lambdas ignored, refusal can be conservative for exotic flows.

## Checkpoint: Python Protocol as a source (2026-12-22)

- Python frontend: `class X(Protocol)` with stub methods -> IR `interface` (bases that are Protocols become `extends`); a normal class
  inheriting a Protocol records `implements`. Protocol classes are not constructible.
- Evidence: `behavior.rs::python_protocol_dispatch_matches_in_rust` (real Python vs rustc-compiled trait dispatch, two protocols on one class).
- Still open: Python generics (`TypeVar`/`Generic[T]`) as a source, structural (non-inherited) protocol conformance.

## Checkpoint: Python generics as a source (2026-12-22)

- Python frontend: module `TypeVar` symbols; generic functions (TypeVars used in the signature become scoped `type_parameters`);
  `class X(Generic[T])`; `Box[int]` annotations lower to `Generic { base: Named, args }`; method calls on generic receivers.
- Evidence: `behavior.rs::python_generics_match_in_rust` (real Python vs rustc, int and str instantiations) and refusal tests.
- Still open: cross-module TypeVars, `Protocol[T]`, bounded/constrained TypeVars, generic methods.

## Checkpoint: generic constraints (2026-12-22)

- IR: `TypeParameter.bounds` (interface ids; optional JSON; validator treats them as type references).
- TS `T extends Shape` and Python `TypeVar("T", bound=Shape)` lower when the bound is an interface/Protocol; others refused.
- Backends: Rust `T: Shape` (and `T: Clone + Shape` on class impls); Python `bound="Shape"`; non-interface bounds refused.
- Evidence: Node/Python/Rust behavior tests (`bounded`) and IR round-trip/tamper tests.
- Still open: bounds on generic-class receivers (`this.item.area()` needs member-chain method calls), multiple bounds in TS, union/primitive constraints.

## Checkpoint: Go backend (2026-12-22)

- NEW third target language. `go_backend.rs` (Rust-only first-party code; the Go toolchain is only a test oracle) generates a flat Go package from
  the shared IR: functions, classes (struct + constructor + pointer methods), interfaces, generics with interface constraints, enums, checked
  integer arithmetic, string concatenation.
- Evidence: TypeScript fixture compiles with `go build`/`go vet` and matches Node on 35 calls (together with Python and Rust);
  the Python fixture app (calc, counter, color, lists, shapes, boxes) matches real Python on 15 calls; overflow panics; truthiness and `and`
  are refused with nothing published (`tests/go_backend.rs`, `tests/ts_behavior.rs`).
- Not done: Go for `for`/`switch`/exceptions/async/maps/optionals/inheritance, multi-package output, `gofmt` normalization of output,
  Go as a *source* language, cross-platform runs (Linux only).

## Checkpoint: member-chain method calls (2026-12-22)

- TypeScript frontend gained a pre-pass class-field table (`ClassTable`, `scan_class_fields`) and `receiver_type`, so `this.item.m()` / `a.b.m()`
  type-check instead of being refused. Bounded generic classes now work with real behavior (four-way agreement incl. Go).
- Refusal evidence: `frontend_properties.rs::member_chain_method_calls_are_typed_through_class_fields`.
- Not done: Python-source chains, call-result receivers, explicit generic `new` type arguments.

## Checkpoint: Python member chains (2026-12-22)

- Python frontend: `PyClassTable` + `scan_class_fields` (class annotations and folded `__init__`) + `receiver_type`; `self.a.area()` / `p.a.area()` accepted,
  untyped chains refused. `pair_total` matches real Python in Rust and Go.

## Checkpoint: Go switch + TypeScript switch-case bug fix (2026-12-22)

- BUG FIXED (frontend): `lower_switch_body` used `child_by_field_name("body")`, which returns only the first statement of a `case`, silently dropping the
  rest (e.g. `n = 10; break;` lost the `break`). Backends happened to refuse the result, so no wrong output shipped, but valid programs were rejected.
  Regression: `frontend_properties.rs::switch_case_keeps_every_statement`; behavior: `sw` in `ts_behavior.rs` (Node = Python = Rust = Go).
- Go backend: `switch` with grouped empty cases; fall-through refused.
- Flaky-test hunt: one unexplained failure in a full run was not reproduced in 11 further full runs (3 under CPU load). Unresolved, not diagnosed.

## Checkpoint: Go exceptions, `new C<T>()`, `new C().m()` (2026-12-22)

- Go: `throw`/`try`/`catch`/`finally` via panic/recover (nested try verified against Node); control flow escaping a try closure refused.
- TypeScript: explicit `new X<T>(...)` type arguments are validated (must resolve); `new C(...).m()` and parenthesized receivers typed.
- Not done: call-result receivers (`f().m()`; needs function return-type table), JavaScript frontend (needs JSDoc typing design; plain JS has no types and the
  frontend refuses untyped declarations), Go maps/optionals/async, Python/Rust exception targets.

## Checkpoint: call-result receivers (2026-12-22)

- TS and Python frontends type `f().m()` via function return-type tables; refusal tests in `frontend_properties.rs`; behavior `via_factory` in both fixtures.

## Checkpoint: Python exception fix (2026-12-22)

- BUG FIXED (Python backend): `throw "x"` emitted `raise "x"`, invalid Python (TypeError); it only appeared to work because `except Exception` caught the TypeError,
  and the catch binding held the TypeError instead of the thrown value. Now raises `_UniversalThrown(value)`; catch re-raises non-source exceptions and binds the value.
- Rust target still refuses `throw`/`try`.

## Checkpoint: flaky test identified (2026-12-22)

- Captured by looping the workspace suite (failed on run 25 of a 25-run loop; roughly 1 failure per ~15-25 full runs):
  `apps/universal-cli/src/main.rs::mcp_conversion_job_runs_to_a_pollable_result` panicked in *test teardown*
  (`remove_dir_all` -> `DirectoryNotEmpty` on the job-state directory) while the finished job's background threads were still writing.
  Cause is hypothesized (late progress persistence), not proven; product behavior (status/results) was unaffected in the observed failure.
  Mitigation: teardown retries (`remove_dir_all_retrying`). If it recurs, investigate whether progress persistence can land after terminal status.

## Checkpoint: JavaScript (JSDoc) frontend + frontend fixes (2026-12-22)

- NEW `javascript_jsdoc.rs`: JSDoc -> TypeScript normalization feeding the TS lowering; Node = Python = Rust = Go on the JS fixture; untyped JS refused.
- BUGS FIXED (both frontends): comments in blocks/class bodies were refused; functions that return a value without a return annotation were typed as unit.
- Not done: IR spans map to normalized text, arrow-function/`@typedef`/nullable JSDoc, CommonJS `require`.

## Checkpoint: Rust exceptions (2026-12-22)

- Rust backend: `throw`/`try`/`catch`/`finally` via `resume_unwind`/`catch_unwind` with a cross-module marker; Node = Go = Python = Rust, stderr clean.
  Thrown values are not carried in Rust; catch bodies reading the binding are refused.

## Checkpoint: JS arrow functions; CI pinning blocked (2026-12-22)

- JavaScript: top-level `const f = (..) => ..` declarations rewritten to functions before the JSDoc pass; Node = Python = Rust = Go; untyped arrow refused.
- CI SHA-pinning remains BLOCKED: the session's GitHub access is scoped to this repository, so third-party action commit SHAs cannot be resolved here, and hashes are
  not invented. Owner action: pin `actions/checkout`, `dtolnay/rust-toolchain`, `Swatinem/rust-cache`, `actions/upload-artifact`, `actions/download-artifact`
  to full commit SHAs (e.g. with `pin-github-action`/Dependabot) and fix Actions billing/settings so jobs start.

## Checkpoint: Go as a source language (2026-12-22)

IMPLEMENTED: `crates/universal-project/src/go_semantic.rs` (Tree-sitter Go; new dependency
`tree-sitter-go` 0.25, `cargo deny`/`cargo audit` clean), `SourceLanguage::Go` routing, and
backend support for boolean `and`/`or` and grouped switch cases (Python/Rust). TESTED:
real `go run` of the original source equals generated Python, Rust and Go on 15 calls;
8 refusal cases publish nothing. NOT DONE: Go maps/interfaces/generics/multi-value returns,
multiple packages, imports, integer division/modulo, wrapping overflow semantics.

## Checkpoint: flaky MCP test re-looped (2026-12-22)

`mcp_conversion_job_runs_to_a_pollable_result` was run 30 times in isolation after the
teardown-retry change: 0 failures. The original failure rate was ~1 in 15-25 full-suite runs,
so this is encouraging but not proof (isolated runs, not under full-suite load); root cause
remains unproven.

## Checkpoint: nullable values (2026-12-22)

IMPLEMENTED/TESTED: TS `null` literal, `T | null` params, `x is None` in Python, Option handling in
Rust (unwrap on guarded reads; see SEMANTIC-COMPATIBILITY). Before this, Rust emitted
uncompilable code for an optional used in arithmetic. NOT DONE: flow-sensitive narrowing proof,
optional assignment in Rust, Go optionals, `undefined` distinct from `null`.

## Checkpoint: Python `is None` (2026-12-22)

IMPLEMENTED/TESTED: Python frontend accepts `is None` / `is not None`; Python -> Rust output
matches real Python (`ts_nullable.rs`). Other identity tests and membership (`in`) remain refused.

## Checkpoint: Go optionals (2026-12-22)

IMPLEMENTED/TESTED: optional primitive parameters in the Go target (`*T`), verified against Node
with Python and Rust (`ts_nullable.rs`). NOT DONE: optional locals/fields/returns in Go, maps.

## Checkpoint: JSDoc nullable types (2026-12-22)

IMPLEMENTED/TESTED: `{?T}` and `{T|null}` in JS (Python and Rust vs Node). NOT DONE: `@typedef`, `[param]`.

## Checkpoint: frontend robustness (2026-12-22)

FOUND AND FIXED: the Go frontend overflowed the stack (process abort) on deeply parenthesized input
(depth 5,000 at an 8 MiB stack). All three Tree-sitter frontends (Go, Python, TypeScript) now refuse
syntax deeper than 200 levels with an iterative check before lowering; regression tests cover depths
up to 50,000. Go joined the proptest robustness suite (2,000 cases per property run once, no panics)
and has a `fuzz/` target (`go_frontend`). NOT DONE: `cargo fuzz` itself has never run (no nightly
toolchain or cargo-fuzz in this environment); the proptest suite is the substitute, not equivalent.
Whether Python/TypeScript overflowed before the guard was not checked.

## Checkpoint: unsafe/FFI audit (2026-12-22, inventory updated 2026-12-23)

Audit of first-party code: the only `unsafe` is in `apps/universal-cli/src/main.rs`, now four functions
(`terminate_process_group` on Unix: `kill(-pid, SIGKILL)` for the child's own process group, pid range-checked;
`process_is_alive` on Unix: `kill(pid, 0)` with pid range-checked, signal 0 sends nothing;
`process_is_alive` on Windows: `OpenProcess`/`GetExitCodeProcess`/`CloseHandle`, handle always closed;
`replace_private_file` on Windows: `MoveFileExW` with NUL-terminated buffers alive across the call).
Reviewed by reading, not by an independent reviewer. The Windows functions are not compiled or run in
a Linux environment and the Unix ones are not exercised on Windows. Policy now enforced by the compiler:
workspace lint `unsafe_code = "deny"` for every first-party crate, with `#[allow(unsafe_code)]` only on those
four functions; any new unsafe fails the build. Dependencies' unsafe (e.g. Tree-sitter C code) is out of scope
for this audit. The current inventory with per-function justification is in `docs/RUST-ONLY-IMPLEMENTATION.md`
and `docs/THREAT-MODEL.md`.

## Checkpoint: performance gate (2026-12-22)

FOUND AND FIXED: quadratic method collection in the Go frontend (2.5x faster at 100 modules). TESTED: scaling-ratio gate
for all three frontends. NOT DONE: absolute-time baselines/regression gating in CI (CI does not run), backend/transaction/
plugin benchmarks.

## Checkpoint: array length (2026-12-22)

IMPLEMENTED/TESTED: IR `Length` node, three frontends, three backends, strict (de)serialization, behavior tests against
Node/Python/Go. Found while probing: `len` was unsupported everywhere. NOT DONE: indexing in Rust/Go, string length,
Go `int` vs `int64` are conflated by the Go frontend (it accepts some programs real Go would reject).

## Checkpoint: array indexing reads (2026-12-22)

IMPLEMENTED/TESTED: index reads in Rust and Go backends (Python oracle, plus out-of-range panic check); Rust index
assignment refused. NOT DONE: verified Go index assignment, string indexing, negative-index wraparound parity.

## Checkpoint: Go index assignment (2026-12-22)

CORRECTION: the previous checkpoint's doc said the Go backend emitted index assignment; it actually refused it. It now
emits it and aliasing with the caller's slice is verified against Python (`length.rs`). Rust still refuses (owned `Vec`).

## Checkpoint: loops, compound assignment, reserved words (2026-12-22)

IMPLEMENTED/TESTED: TS C-style `for`, `++/--/+=/-=/*=`, IR identifier-renaming pass for Python/Rust reserved words
(found by a probe program: a function named `loop` generated invalid Rust). NOT DONE: Go ternary (`?:`) mapping, `%`
operator (no IR operator yet), `continue` in three-clause loops, reserved-word handling for DTO paths and Go beyond its table.

## Checkpoint: Windows baseline reproduced (2026-12-22, master-plan Phase A)

- This workspace is a snapshot (`Universal-Compiler-main`) with NO `.git` directory. Branch/HEAD
  confirmation, commits, the pull request and the merge (Phases Q/R) cannot be performed here; they need
  the real clone, remote access and owner authorization. Recorded, not silently skipped.
- Platform: Windows (MSVC), Rust 1.99.1, Node 24.22.2, Python 3.11.9, Go 1.27.5.
- Baseline at this snapshot: `cargo fmt --all -- --check` clean;
  `cargo check --workspace --all-targets --locked` clean;
  `cargo test --workspace --locked` 235 tests across 39 test binaries, 0 failures;
  `cargo clippy --workspace --all-targets --locked -- -D warnings` clean;
  `cargo deny check` (advisories/bans/licenses/sources) ok;
  `cargo audit` 158 crates against 1683 advisories, no vulnerabilities.
- Windows-only test-harness portability fixes (no product behavior change): the module-conversion
  temp-dir nonce could collide between parallel tests (now includes an atomic counter); Node ESM
  rejected bare `C:\...` import paths (now `file://` URLs or relative paths with `current_dir`);
  raw stdout comparisons broke on Python's CRLF (now compare logical lines); the Unix-only `walk`
  helper is `#[cfg(unix)]` to keep Clippy clean on Windows.
- Remote CI status is unchanged and BLOCKED (jobs never start; owner Actions/billing action required).

## Checkpoint: master-plan Wave 1 - Phases C+D, E+I, F+M, G+H (2026-12-22)

Integrated and re-verified by the orchestrator after all four lanes finished: fmt and check clean,
`cargo test --workspace` **292 tests, 0 failures**, Clippy `-D warnings` clean, `cargo deny check` and
`cargo audit` clean on Windows with Rust 1.99.1.

- **Phase C/D (IR and frontends):** stored-IR schema-migration read policy (current schema only; older
  invalidated explicitly, newer rejected); `walk_spans`/`source_map` complete source mapping with
  1-based line/column spans; related spans on duplicate-ID diagnostics; Python literal `match` lowers
  to `Switch` with unmodelable patterns refused; Python `if/elif/else` fixed (else was rejected);
  loop `else`, narrowed `except` and `raise ... from` refused instead of silently dropped;
  TypeScript export lists, re-exports, default/namespace/side-effect imports and decorators refused
  explicitly instead of dropped; CommonJS refused in the JSDoc frontend; Go tagless `switch` added
  with oracle evidence. Map/set expressions remain blocked on cross-lane exhaustive matches;
  ownership metadata and generic interfaces remain.
- **Phase E/I (conversion and discovery):** project-conversion inventory with eight-way file
  classification, module/dependency graphs, entry points, application roles, assets/config/test/build
  classification, env-var references and explicit non-claims (`project-inventory.json`,
  `project-resources-not-migrated` diagnostic); Go ternary and three-clause `for` with `continue`,
  extended Go reserved words, and Pydantic keyword renaming with aliases; manifest adapters for Maven,
  Gradle, Go modules, .NET, SwiftPM, CMake/Meson, Dart/Flutter, Bun, uv/Poetry/Pipfile and
  requirements formats, with a richer dependency graph. No package manager is executed.
- **Phase F/M (plugins and security):** hardened process-isolated runtime (bounded line reader,
  write-stall deadline, desync termination, atomic staging, duplicate-ID and symlink rejection,
  re-fingerprinted installs, bundle SHA-256); validator compile-time API and conformance runner;
  provider kinds formally deferred with reasons; WASI sandbox risk decision recorded and native
  plugins marked TRUSTED/UNSANDBOXED; expanded threat model and adversarial tests (Windows
  junction/device names, journal tampering, cache poisoning, concurrent publish races, plugin
  protocol abuse). Bundle digest in CLI fingerprints and plugin signing remain.
- **Phase G/H (MCP and CLI):** one shared support-matrix source of truth for CLI and MCP catalogs;
  new bounded `universal_get_validation_results`/`universal_get_provenance` tools; real dependency
  mappings in `universal_list_dependency_actions`; richer preview; plan/source binding check;
  added the missing `preview` command and `jobs result`; per-command flag validation; Go target
  validation coverage; wizard journey fixes; protocol contract tests (schema shape, elicitation
  gating, cross-workspace isolation, retry, plan/source mismatch). Real coding-agent integration
  test remains environment-blocked.

## Checkpoint: master-plan Wave 2 - Phases B, J, K (2026-12-23)

Re-verified by the orchestrator after both lanes finished: `cargo test --workspace` **330 tests, 0
failures**; fmt, check, Clippy `-D warnings`, `cargo deny check` and `cargo audit` clean on Windows
with Rust 1.99.1.

- **Phase B (semantic correctness):** reusable semantic harness (`tests/fixtures/behavior_harness`)
  that runs the real CLI conversion, executes the source with the official runtime as oracle,
  compiles and links generated Rust, compares logical output lines and asserts refusals publish
  nothing. Added 9 Python->Rust and 13 TypeScript behavior tests plus ~15 hazard cases. Fixed:
  checked integer division, reference iteration of `Vec`, `HashMap` element reads, boolean-only
  `!`, `mut` class parameters, Python `not`, dict-read lowering. Refused instead of mistranslating:
  TS default parameters, class field initializers, sparse arrays, mixed string concatenation,
  loose/cross-type equality, object identity equality, collection truthiness; Python string
  repetition and mixed string comparisons. `SEMANTIC-COMPATIBILITY.md` rows corrected to reality.
- **Phase J (toolchain):** complete detection (explicit classification, bounded probes, real
  binary-format/architecture inspection, SHA-256 fingerprint explicitly not a signature),
  installation kept UNAVAILABLE with a structured refusal listing the eight required controls and
  the owner action, and a full execution policy (exact executable, structured argv, allowlisted
  environment, timeout, output caps, process-tree termination, parsed rustc JSON diagnostics,
  recorded consent).
- **Phase K (incremental/performance):** versioned cache keys with payload-integrity digests,
  bounded/evicting/atomic plan cache with schema migration, `cache stats|inspect|clear`, bounded
  probe concurrency, and a std-only benchmark suite with a stored machine-readable Windows
  baseline in `benches/`. Output-file reuse and per-file incremental compilation remain open.

Cross-lane remaining items recorded for Wave 3: map/set expressions end to end, IR `%` operator,
ownership/mutability metadata, generic interfaces, Go string indexing, plugin bundle digest in
fingerprints, output-file reuse, application-level benchmarks, and the final docs/support-matrix
freeze.

## Checkpoint: master-plan Wave 3a - compiler-core cross-lane completion (2026-12-23)

Re-verified by the orchestrator: `cargo test --workspace` **342 tests, 0 failures**; fmt, Clippy
`-D warnings`, `cargo deny check` and `cargo audit` clean on Windows with Rust 1.99.1.

- **IR:** `Modulo` (floor, Python) and `Remainder` (truncating, TS/JS/Go) keep source meaning;
  `Map`/`Set` expression nodes with ordered entries; `LocalBinding.mutable`;
  `InterfaceDeclaration.type_parameters`. Each has serializer, strict reader, validator,
  source-span walker, renamer and round-trip/tamper tests.
- **Frontends:** all four lower the new forms where honest (`%`/`%=`; Python dict/set literals;
  generic interfaces from TS; mutability from `const`/`let`/`var`/reassignment); tsconfig JSONC
  evidence with unhonored options refused; bounded incremental tree-sitter parse reuse with
  `Tree::edit` invalidation and a determinism test.
- **Backends:** Python renders `%` and ordered dict/set; Rust `numeric::rem`/`rem_trunc` give exact
  floor/truncating semantics with zero-divisor refusals, `let mut` from mutability, and generic
  `Protocol[T]`; Go `uniRemFloor`/`uniRemTrunc` and string-index refusal. Rust and Go refuse
  map/set expressions rather than silently reordering them.
- `move_check` treats loop iterables as moves unless iterated by reference.
- Deliberate limits documented at that time: TS `new Map`/`new Set` refused (no member-operation IR);
  generic interfaces render only in the Python target (Rust cannot name the trait
  instantiation; Go forbids type parameters on interfaces). Later superseded for `size`/`has`,
  empty `new Map()`/`new Set()` and Rust generic interfaces (see the Wave 4 checkpoint).

## Checkpoint: master-plan Wave 3b - pipeline/product completion (2026-12-23)

Re-verified by the orchestrator: 351 tests, 0 failures; fmt, Clippy `-D warnings`, `cargo deny check`
and `cargo audit` clean on Windows with Rust 1.99.1.

- **Output-file reuse (Phase K):** bounded/evicting in-memory target-output cache (16 entries /
  16 MiB) keyed by schema version, compiler/IR/plugin-API environment, project name, output
  strategy, whole-IR SHA-256 digest (file contents plus transitive dependencies), IR
  schema/version, target role and configuration, and every plugin's identity/version/bundle
  digest. Per-file and payload digests are re-verified before reuse; corrupted entries are
  discarded. The module IR cache now also verifies a stored digest. Hit/miss appears in the
  conversion result, CLI output and `universal cache stats`; a determinism test proves a hit
  publishes byte-identical output to a clean build. A persistent on-disk level (64 entries /
  64 MiB) was added in Wave 4, so reuse also survives across processes.
- **Plugin bundle digest:** frontend/backend default `version()`/`bundle_digest()` plus
  `PluginBundleIdentity` for resolver/validator digests all feed `config_fingerprint`, the
  manifest, provenance, report and dynamic plugin catalog; a test proves the fingerprint changes
  when the digest changes while content stays identical.
- **Rust module target:** emits a deterministic `Cargo.toml` with a sanitized package name and no
  invented dependencies.
- **Report surfacing:** CLI `report` and MCP `universal_get_conversion_report` include
  `project-inventory.json` when present (optional, so older outputs still work).
- **Benchmarks:** `universal-application/benches/workloads.rs` measures planning, backend
  generation, publishing, multi-target generation, plugin invocation and module-cache hit/miss;
  results recorded in `docs/BENCHMARKS.md` with environment metadata.
- **Float division:** Python-source float division now uses a checked Rust adapter (zero divisor
  panics, matching `ZeroDivisionError`); TypeScript/Go sources keep IEEE infinity semantics. The
  TypeScript→Python zero-division divergence was reported here; it was later fixed in Wave 4 with
  an IEEE-faithful Python helper.

## Checkpoint: master-plan Wave 4 - semantics, plugin/discovery/security, product/CI (2026-12-23)

Re-verified in this pass: `cargo test --workspace --locked` **385 tests, 0 failures** (46 test-result
suites including doc tests); fmt, check, Clippy `-D warnings`, `cargo deny check` and `cargo audit`
clean on Windows with Rust 1.99.1.

- **Compiler semantics:** floor division (`//`) is a first-class IR node (`FloorDivide`) rendered
  as native Python `//`, Rust `numeric::div_floor` and Go `uniDivFloor`, with zero-divisor and
  `i64::MIN / -1` handling, behavior-tested against real Python; membership (`in`) lowers to the
  new IR `Contains` node for Python dict/set and renders `contains_key`/`contains` in Rust; Rust
  string indexing uses `chars().nth(..)`; Rust accepts number/string truthiness; TypeScript
  `Map`/`Set` annotations resolve and `size`/`has` convert (empty `new Map()`/`new Set()`
  included; Go refuses `has` because its map/set types are not represented); TypeScript→Python
  division uses an IEEE-faithful helper; Rust renders generic interfaces as a generic trait
  with an inferred `impl`.
- **Plugin, discovery and security:** optional `.trust.json` digest pinning; retained version
  history (three bundles) with `PluginStore::history`/`rollback`, `universal plugins rollback` and
  junction refusal; atomic journal phase writes (a swapped symlink is replaced, never followed);
  case-folded output-collision and approval expiry/action-binding adversarial tests; fresh-eyes
  review recorded in `THREAT-MODEL.md`; manifest adapters for Maven (parent/profiles/imported
  BOMs), Gradle version catalogs, a bounded YAML subset, Yarn classic/Berry, pnpm and Bun
  lockfile inventories, and manifest path normalization.
- **Product/CI:** `convert --source-language` and the wizard prompt (rejected on other commands);
  `validate --run` compiles generated Rust module crates and Go output under `shared/`;
  third-party CI actions are pinned to full commit SHAs with a fuzz-smoke job, benchmark compile
  check, SBOM artifact upload, timeouts and failure-log artifacts; the persistent on-disk
  module-output cache gives cross-process output reuse and is reported by `cache stats|inspect`.
- **Flaky-test hardening and Phase L depth:** 33 temp-path helper sites in CLI integration tests
  gained a process-wide atomic counter (coarse clocks can no longer collide), the module-output
  convert test uses unique source content so a warm persistent cache cannot turn its expected
  miss into a hit, and new proptest properties cover the YAML subset parser (no panic on
  arbitrary text, flat-mapping round trip, bounded nesting depth).

## Master progress board (2026-12-23)

States follow the master plan's vocabulary: NOT STARTED, IN PROGRESS, IMPLEMENTED,
VERIFIED, BLOCKED. A phase is VERIFIED only when its acceptance evidence exists and was
reproduced; percentages are not estimated from commit counts.

| Phase | Objective | Current state | Evidence |
|---|---|---|---|
| A | Reconcile repository, docs, baseline and current CI | VERIFIED | Workspace suite green locally and in CI on Windows/Ubuntu/macOS (PR #19, exit 0); docs reconciled; release v0.5.0 published with all platform artifacts, SBOMs, checksums and attestations. macOS hosted runners intermittently fail to acquire capacity (job never starts), which is infrastructure, not code. |
| B | Semantic correctness across current pairs | IN PROGRESS | Behavior harness (`tests/fixtures/behavior_harness`), `behavior.rs`, `ts_behavior.rs`, `ts_nullable.rs`, `length.rs`, `go_backend.rs`, and one `*_frontend.rs` behavior suite per source language (13 frontends × Python/Rust/Go drivers, oracle-backed where a toolchain exists); per-construct table in `docs/SEMANTIC-COMPATIBILITY.md`. Python→Rust float zero division is checked (`python_float_division_by_zero_is_checked_in_rust`). Open: full audit of the DTO and scaffold pairs. |
| C | IR completeness and source mapping | IN PROGRESS | Versioned IR with strict readers, spans and source map; Wave 3a added `Modulo`/`Remainder`, map/set expressions, `LocalBinding.mutable`, generic interface parameters; Wave 4 added `FloorDivide` and `Contains`. Ownership is currently behavioral (Rust `&str` borrowing, Go pointers), not an IR field; an explicit ownership field is a schema-v2 change. Map/Set operations cover literals, `size`, `has`/`Contains`, index reads, `get` via the IR `MapGet` node (absent-key optional semantics; TS `map.get`, Python `dict.get`), statement `map.set(k, v)` as index assignment (Python `m[k] = v`; Rust `insert` for locally created maps only, parameter maps refused because Rust takes them by value), and statement `set.add(v)` via the IR `SetInsert` node with the same local-only Rust rule, `delete` via the IR `CollectionDelete` node (boolean result; identifier receivers only), and statement `clear()` via the IR `CollectionClear` node with the same local-only Rust rule. Go refuses map/set types because they are not represented. Iteration order remains refused because the targets disagree. Open: ownership metadata (schema v2), iteration semantics, richer pattern matching beyond literal switch cases. |
| D | Frontend language roadmap | IN PROGRESS | Bounded semantic frontends for TypeScript, Python, JavaScript (JSDoc), Go, Java, Rust, C, C++, C#, Kotlin, Dart, Swift, Scala, Zig, PHP, VB.NET and Objective-C, each with behavior evidence and explicit refusals; remaining programming languages (F#, OCaml, Haskell, Nim, Julia, Solidity, PowerShell, Elixir, Erlang, Ruby, Lua, Perl, R, Clojure, Bash) join as further bounded slices with oracle tests; markup/data languages stay identified-only assets. |
| E | Backends and full project conversion | IN PROGRESS | Python, Rust and Go module backends; Pydantic and Rust DTO backends; two scaffolds. Multi-file project conversion with inventory exists; general semantics-preserving conversion does not. |
| F | Plugin runtime, sandbox and extension ecosystem | VERIFIED (bounded) | Runtime dispatch for frontend/backend/resolver/validator; install/replace/remove/rollback with retained version history; `.trust.json` digest pinning; Ed25519 bundle signing (domain-separated digest, signature field in manifest, enforced when present); WASI plugins run in-process under wasmtime with a read-only preopened bundle directory and fuel/memory/wall-clock limits, native plugins are process-isolated. Provider kinds manifest/conformance only. |
| G | MCP completeness and independent clients | VERIFIED (bounded) | 36+ tools, SEP-2663 tasks, progress, elicitation, workspace authorization; independent coding-agent-style acceptance tests drive the real binary over stdio through the official rmcp client API (`mcp_client.rs`), plus raw-stdio (`mcp_stdio.rs`) and job-lifecycle (`mcp_jobs.rs`) suites in CI. Destructive operations remain local-only by design. |
| H | CLI workflow and product completeness | VERIFIED | Full command surface in `universal --help`; wizard (with multi-selection), watch, preview, jobs, cache, report, recover; `plugins install/remove/rollback`; `convert --source-language` covering all 13 frontends; `cache stats/inspect` reports the persistent module-output disk cache. |
| I | Discovery/dependency/framework intelligence | IN PROGRESS | Manifest adapters (Cargo, npm/Yarn/pnpm/Bun, Python, Maven, Gradle, Go, .NET, SwiftPM, CMake/Meson, Dart/Flutter), bounded YAML subset, dependency graph, framework evidence, explicit mapping table, plugin resolver. Package/module resolution is bounded; no package managers run. |
| J | Toolchain management and safe execution | IN PROGRESS | Detection, fingerprints, fixed-command execution policy implemented; installation UNAVAILABLE (owner action in `docs/TOOLCHAINS.md`). |
| K | Incremental compilation and performance | IN PROGRESS | Plan cache, module IR cache, two-level output cache (in-memory plus persistent on-disk with cross-process reuse), per-file parse-tree cache (64 entries, content-keyed, shared by every frontend), benchmarks and a scaling gate. Open: true per-file incremental IR extraction — frontends are project-scoped (cross-file references), so IR reuse is keyed by whole-project fingerprint. |
| L | Tests, fuzzing and quality | VERIFIED | Full workspace suite across Windows/Ubuntu/macOS CI, property tests (IR, frontends, specs, YAML subset), five fuzz targets with recorded CI smoke execution (nightly, green on PR #19 and `main` runs), benchmarks with a scaling gate, adversarial/determinism suites, supply-chain audit (`cargo deny`/`cargo audit`) in CI and release. |
| M | Security and transaction review | IN PROGRESS | `docs/THREAT-MODEL.md`, adversarial tests, journaled recovery, plugin digest pinning, retained rollback history and the Wave 4 fresh-eyes review. Independent external security review outstanding; native plugins are trusted/unsandboxed by decision. |
| N | Cross-platform CI and supply chain | VERIFIED (macOS runner intermittent) | Hosted runners execute on the public repository: windows and ubuntu green, supply-chain green, bounded fuzz-smoke green; the macOS job is intermittently cancelled by runner capacity after 15 minutes with no runner and has also passed (including in the final release run). Third-party actions are pinned to full commit SHAs. |
| O | Release artifacts and installation | VERIFIED | `v0.1.2` release published (https://github.com/eliosmernica15/Universal-Compiler/releases/tag/v0.1.2): `universal-windows-x86_64.zip`, `universal-linux-x86_64.tar.gz`, `universal-macos-native.tar.gz`, each with a CycloneDX SBOM and SHA-256 checksum; attestations verified from a clean publish job. The workspace version string remains `0.1.0` (release tags are `v0.1.x`); aligning them is a follow-up. |
| P | Documentation/support matrix freeze | IMPLEMENTED | Wave 4 and this pass reconciled README, support matrix, semantic compatibility, architecture, CLI/MCP/plugin/threat-model docs, benchmarks, project spec, interactive workflow and changelog against the code (source-language selection, plugin rollback, two-level caches, Map/Set operations, floor division); the stale CLI-validation gap for `--source-language` was closed. Owner review pending. |
| Q | PR, review and main merge | VERIFIED | PRs #1 (consolidated productionization), #2 (SBOM serial number) and #3 (resilient release publishing) reviewed and merged into `main`; `main` was `5d84341` at the `v0.1.2` release. The owner authorized the merge. |
| R | Post-merge verification | VERIFIED | `origin/main` tree is byte-identical to the verified branch tree; post-merge CI green on windows and ubuntu (macOS intermittent); `v0.1.2` artifacts, SBOMs, checksums and attestations verified by the publish job; release published. |

## Still not done (current)

Externally blocked phases:

- **N - cross-platform CI.** Third-party actions are pinned to full commit SHAs in
  `.github/workflows/`, but jobs are still never assigned a runner. Owner action: fix
  GitHub Actions billing/settings. CI has never started a job, so Windows/Linux/macOS
  remote results are unverified, not green.
- **O - release artifacts and installation.** Owner action: after a green CI, create and push a
  `v*` tag, let the release workflow build the three native artifacts, verify their SHA-256
  checksums, SBOM and GitHub attestations, then publish the release. Until then, building from
  source is the only supported installation.
- **Q - PR and merge.** Owner action: from the clone, open the PR from
  `implementation/productionization` into `main`, request review, and merge with the
  repository's permitted strategy. The workspace is a git repository, but the orchestrator
  owns git and no owner authorization to merge exists.
- **R - post-merge verification.** Owner action: after Q, run the main-branch CI and smoke tests,
  rebuild and verify the tagged artifacts, and confirm README, matrix and changelog match the
  released behavior.

Open engineering items (not externally blocked):

- WASI/WASM plugin sandboxing is deferred; native plugins remain trusted and unsandboxed until
  the owner accepts the risk or approves the new dependencies and bundle format.
- Plugin signing: the bundle SHA-256 digest proves integrity, not publisher identity.
- Generic interfaces render in the Python and Rust targets (Rust infers the `impl` type
  arguments from the implementing methods); Go forbids type parameters on interfaces.
  Rust still refuses bounds on generic interfaces and a generic interface extending
  another generic interface.
- Map/Set operations beyond `size`/`has` (`get`, `set`, `add`, `delete`, `clear`,
  iteration, indexing) are refused; the IR cannot represent them.
- Python→Rust float division by zero still differs (Python raises, Rust yields infinity);
  a literal zero divisor is refused. TypeScript→Python now reproduces IEEE results.
- A real coding-agent MCP integration test is environment-blocked; an independent rmcp client
  is the current evidence.
- No independent security review has been completed.
- `cargo-fuzz` needs nightly and a Unix-like host; the five targets exist and CI now has a
  bounded fuzz-smoke job, but no fuzz run has executed in this environment (Windows).

## Final Phase L evidence pass (2026-12-23, this snapshot)

Platform: Windows (MSVC), x86_64, Rust 1.99.1, Node 24.22.2, Python 3.11.9, Go 1.27.5.
Commands were run from the workspace root in this snapshot; `cargo` commands use
`--locked`.

| Command | Result |
|---|---|
| `cargo fmt --all -- --check` | exit 0, no changes |
| `cargo check --workspace --all-targets --locked` | exit 0 |
| `cargo test --workspace --locked` | 385 passed, 0 failed (46 test-result suites including doc tests; re-run in Wave 4) |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | exit 0, no warnings |
| `cargo deny check` | exit 0: advisories/bans/licenses/sources ok (warnings only: unused 0BSD/BSD-2-Clause/BSD-3-Clause/ISC allowances; duplicate `syn` and `windows-link` entries in the lock graph) |
| `cargo audit` | exit 0: 158 locked crates scanned against 1683 advisories, no vulnerabilities |
| `cargo build --workspace --release --locked` | exit 0; `target/release/universal.exe version` prints `universal 0.1.0 (schema 1)` |

Unverified at this snapshot: remote GitHub Actions (never starts), Linux and macOS runs,
fuzzing (nightly/Unix only), and the release artifacts (no tag). The Windows result is the
only reproduced baseline; earlier Linux checkpoints in this file are history for older
commits.

## Final checkpoint: merged and released (2026-12-23)

- Repository made public by the owner; hosted runners then executed (the earlier
  zero-step failures were account Actions billing/settings, not source failures).
- Branch `implementation/productionization` pushed and merged through PRs #1, #2 and #3
  into `main` (owner-authorized). `main` = `5d84341` at release time.
- Release `v0.1.2` published with Windows, Linux and macOS artifacts, CycloneDX SBOMs,
  SHA-256 checksums and verified artifact/SBOM attestations:
  https://github.com/eliosmernica15/Universal-Compiler/releases/tag/v0.1.2
- Executed CI evidence: windows, ubuntu, supply-chain and bounded fuzz-smoke green;
  macOS green in the final release run after repeated runner-capacity cancellations.
- Final local gate on the merged tree (Windows, Rust 1.99.1): fmt, check, Clippy
  `-D warnings`, `cargo deny`, `cargo audit` clean; workspace suite green.
- Remaining follow-ups, none blocking the release: macOS release artifact for `v0.2.0`
  (runner capacity), WASI plugin sandbox (deferred by decision), independent external
  security review, further language frontends and framework mappings.

## Checkpoint: final wave - Java frontend, plugin signing, per-file reuse, MCP dispatch, 0.2.0 (2026-12-23)

Merged to `main` as PR #5 (merge commit `42e35c64`), released as `v0.2.0`:
- Java source frontend with JDK oracle evidence (Java -> Python/Rust/Go) and a precise
  supported subset/refusal list; wired into the CLI source-language selection and the
  cached IR extractor.
- Ed25519 plugin bundle signatures with a trust policy, verified at install and load.
- Per-file incremental output reuse with dependency-aware invalidation.
- MCP conversion jobs accept `source_language` and the four plugin selectors.
- Workspace version aligned to 0.2.0.
Release `v0.2.0` published Windows and Linux artifacts (SBOMs, checksums, attestations).
The macOS build job was repeatedly cancelled by GitHub macOS runner capacity (no runner
assigned, 15-minute cancellations); it has passed on other runs (including `v0.1.2`).
This is runner infrastructure, not a code failure.

## Checkpoint: multi-source/multi-target engine - Milestone A (2026-12-23)

Plan document: `UNIVERSAL_MULTI_SOURCE_MULTI_TARGET_RUST_COMPILER_ENGINE_MASTER_PROMPT.md`
(owner-supplied; section 20 defines milestones A-J). Branch
`feat/multi-source-multi-target-engine`, created from `origin/main`; HEAD `8ea6d70`, clean
tree at the time of this record. The orchestrator owns git operations. Earlier records in
this file, including the `v0.1.2` and `v0.2.0` release records and the master progress
board, are unchanged.

Milestones:

- **A - Audit and contracts:** baseline, ADR for multi-source Project IR and the arbitrary
  output list, schema migration policy, architecture diagram, acceptance fixtures.
- **B - Multi-language inventory:** inventory data types, safe file classification,
  grouped readers, component/project boundaries, operational source selectors, CLI
  inventory output.
- **C - Frontend registry and multi-frontend execution:** frontend descriptors and
  registry, existing frontends adapted, bounded concurrent execution, validated
  consumed-file coverage.
- **D - Project IR assembly:** `ProjectIr` and validation, project symbol index and
  module/component graph, contract inventory, preserved language identity and source maps.
- **E - Output schema v2 and target registry:** repeatable output specifications, v1
  compatibility adapter, target descriptors and capability discovery, removal of the
  fixed 1-2 module target limit, collision and resource validation.
- **F - One-source multi-target fan-out:** existing backends reused from `ProjectIr`,
  generalized caches, per-target manifests, multi-output atomic publication.
- **G - Mixed-source one-target conversion:** project-aware lowering for several source
  groups into one target, namespace collision and service-boundary rules, contract
  mapping, explicit refusal of unsupported combinations.
- **H - Mixed-source multi-target fan-out:** the N x M compatibility matrix, partial and
  exclude policies, independent validation, atomic publication.
- **I - CLI/MCP/API parity:** wizard and non-interactive CLI, MCP tools, Rust library
  APIs, one capability catalog.
- **J - Plugins, language expansion and production hardening:** multi-source and
  multi-target plugin contracts, Rust plugin examples, further language frontends,
  security/performance/cross-platform tests, release candidate.

### Milestone A delivered

- ADR
  [`0007-multi-source-project-ir-and-output-list.md`](../architecture/decisions/0007-multi-source-project-ir-and-output-list.md):
  `ProjectIr` composes the existing versioned `SemanticIr` units (language identity,
  semantic profile, source spans and module identity per unit); frontends are selected
  by stable language ID; conversion outputs become a repeatable, independently
  configured list under specification schema version 2 with an explicit adapter for the
  version 1 `backend`/`shared` form. It also fixes the migration policy (version 1
  specifications keep working; stored IR/plan data is migrated, explicitly invalidated
  or rejected, never silently reinterpreted), the fail-closed default, atomic
  multi-output publication, bounded resource limits and the honest support-status
  vocabulary.
- `docs/ARCHITECTURE.md`: target multi-source/multi-target pipeline diagram and crate
  responsibilities, explicitly marked as not implemented.
- This checkpoint and the engine progress board below.

NOT delivered in this bundle: acceptance fixtures (this bundle is documentation only);
no Rust, Cargo, workflow or fixture change was made. The last recorded Windows baseline
(385 tests, 0 failures) is unchanged and was not re-run for this documentation bundle.

### Documentation inventory (Milestone A)

Canonical documents named by the master plan for this work. Only `ARCHITECTURE.md` and
this file are updated in Milestone A; the others are reconciled later, when the matching
capability or schema actually lands, so that no document claims unimplemented behavior.

| Document | Update trigger |
|---|---|
| `README.md` | When multi-source/multi-target workflows are available (not yet). |
| `docs/ARCHITECTURE.md` | Updated: target design section added, marked not implemented. |
| `docs/PROJECT-SPEC.md` | When schema version 2 and the version 1 adapter are implemented. |
| `docs/SUPPORTED-MATRIX.md` | When frontend, target or pair statuses change; no status changes in Milestone A. |
| `docs/SEMANTIC-COMPATIBILITY.md` | When new source/target pairs or constructs are supported. |
| `docs/INTERACTIVE-WORKFLOW.md` | When the wizard selects real project components and multiple outputs. |
| `docs/CLI.md`, `docs/MCP.md` | When the new commands and tools exist. |
| `docs/PLUGINS.md`, `docs/PLUGIN-DEVELOPMENT.md` | When the multi-source/multi-target plugin contracts are implemented. |
| `docs/OUTPUT-SAFETY.md`, `docs/SECURITY.md`, `docs/THREAT-MODEL.md` | When multi-output publication and its new trust boundaries are implemented. |
| `docs/implementation/BUILD_PLAN.md` | Updated: this checkpoint. |

### Multi-source/multi-target engine progress board

States use the same vocabulary as the master plan: NOT STARTED, IN PROGRESS,
IMPLEMENTED, VERIFIED, BLOCKED. The engine program as a whole is **IN PROGRESS**;
milestones A–H and bounded I/J are VERIFIED (below), shipped and covered by CI and
the v0.5.0 release.

| Milestone | Objective | State | Evidence / current limit |
|---|---|---|---|
| A | Audit and contracts | VERIFIED | ADR 0007, target architecture; acceptance fixture (`crates/universal-project/tests/fixtures/inventory/acceptance`) and full-suite CI baseline green on PR #19 and `main`. |
| B | Multi-language inventory | VERIFIED | `read_project_inventory` groups files by language/component with selection resolution; `read_module_sources` single-language guard retained for module conversion. Evidence: `inventory.rs` tests. |
| C | Frontend registry | VERIFIED | Shared registry (`frontend_registry.rs`) with 13 bounded descriptors, status vocabulary, bounded-concurrency execution and span containment. Evidence: `frontend_registry.rs` tests. |
| D | Project IR assembly | VERIFIED | Schema-v1 `ProjectIr` composes per-language units without flattening boundaries, with strict decode and source map. Evidence: `assemble_project_ir` round-trip tests. |
| E | Output schema v2 and target registry | VERIFIED | Repeatable `[[outputs]]` (1-32), v1 adapter, descriptor registry. Evidence: `universal-config` tests. |
| F | One-source multi-target fan-out | VERIFIED | One analysis -> 3+ independent target projects in one atomic operation; byte-identical repeats. Evidence: `multi_output.rs`. |
| G | Mixed-source one-target conversion | VERIFIED (bounded) | Supported groups convert per-language into confined subprojects under one target; boundaries preserved, cross-language calls not merged; untested pairs refused. Evidence: `multi_output.rs::mixed_*`. |
| H | Mixed-source multi-target fan-out | VERIFIED (bounded) | Same pipeline for every selected output; N x M matrix + fail-closed preflight gate publication. |
| I | CLI/MCP/API parity | VERIFIED (bounded) | `inventory`, matrix `compatibility`, `convert --target` shorthand, wizard multi-selection (components, languages, targets), MCP inventory/compatibility tools and v2-spec conversion jobs. Evidence: CLI/MCP suites in CI. |
| J | Plugins, language expansion and production hardening | VERIFIED (bounded) | Plugin runtime (native + WASI), signing, scoped-frontend and confined-backend host validation wired through the CLI (`PluginFrontend`, `FrontendScope`, confined backend checks); 13 bounded language frontends shipped. Further languages join per demand as bounded slices. |

## Checkpoint: multi-source/multi-target engine waves G/H/I (2026-12-25)

- Compatibility service computes the N x M matrix from registered frontend/target
  descriptors and behavior-evidence pairs only; untested pairs are BLOCKED.
- Mixed-source conversion runs all selected frontends, assembles and validates
  Project IR, then generates each language group as its own subproject under every
  selected target directory inside one atomic staged publication.
- CLI: `inventory`, `compatibility --inventory ... --targets ...`, and
  `convert --target ...` shorthand. MCP: `universal_get_project_inventory` and
  `universal_get_compatibility_matrix` (38 tools total).
- Remaining: wizard multi-select parity, MCP conversion jobs over v2 specs,
  framework adapters, further languages (Rust source frontend next per plan 19.2).

## Checkpoint: multi-source/multi-target engine - Milestone J plugin protocol (2026-12-26)

Master plan section 14 / Phase 10 plugin bundle, implemented additively in the
plugin crates only (no manifest, CLI, application or core change):

- **Scoped frontend protocol:** `universal_plugin_api::FrontendScope`
  (`component_id`, `group_id`, `language_id`, `semantic_profile`, all optional)
  with strict serde round-trip and identifier validation;
  `validate_frontend_consumed_files(sent, consumed)` rejects unsafe, duplicate,
  case-colliding or unsent consumed paths and reports sent-but-unconsumed
  files (`FrontendConsumedFiles::unconsumed` / `ensure_complete`) instead of
  silently accepting them. Runtime wire helpers: `frontend_parse_params`
  (legacy shape when scope is empty), `frontend_scope_from_params` (top-level
  fields, nested `scope` also accepted), `frontend_scope_from_result`,
  `frontend_consumed_files_from_result`,
  `validate_frontend_result_consumed_files` (`Ok(None)` for legacy plugins).
- **Confined backend protocol:** optional `output_id` / `output_directory`
  params (`backend_generate_params`, `backend_output_id_from_params`,
  `backend_output_directory_from_params`); `validate_backend_output_confined`
  requires every generated path strictly under the output directory
  (segment-wise, case-insensitive), rejects duplicates/case collisions after
  re-rooting and bounds count/size (1024 files, 1 MiB/file, 8 MiB total), and
  returns files re-rooted relative to the output directory
  (`validate_backend_result_confined` for wire results).
- **Fixture modes** (`universal-plugin-fixture`): scoped frontend echo +
  consumed claim; `UNIVERSAL_CLAIM_UNSENT` (claims an unsent file);
  `UNIVERSAL_CONSUMED_PARTIAL` (partial consumption); backend targets
  `escape-output` (safe path outside its output directory) and
  `collision-output` (case-colliding paths). Legacy targets/shapes unchanged.
- **Conformance:** `check_frontend_scope`, `check_frontend_consumed_files`,
  `check_confined_backend` (`ConfinedBackendCase`), and
  `check_backend_output_confined` added; existing runners unchanged.
- **Docs:** `docs/PLUGINS.md` and `docs/PLUGIN-DEVELOPMENT.md` protocol
  sections describe the exact JSON shapes, validation rules and the unchanged
  native (TRUSTED/UNSANDBOXED) vs WASI (SANDBOXED) distinction.
- **Pending orchestrator follow-up (CLI wiring, not in this bundle):** the
  application traits `ExternalFrontend::parse(sources)` /
  `ExternalBackend::generate(ir)`
  (`crates/universal-application/src/module_conversion.rs`) carry no
  component/output context, and the CLI adapters
  (`apps/universal-cli/src/main.rs`, `PluginFrontend::parse` sends
  `{"files": ...}` and reads only `ir`; `PluginBackend::generate` sends
  `{"ir", "target"}` and reads only `files`) tolerate the additive fields but
  do not send or validate them yet. Wiring: pass scope/output context into
  the adapters (extend the traits or store context on the adapter structs),
  build params with `frontend_parse_params`/`backend_generate_params`, then
  call `validate_frontend_result_consumed_files`/
  `validate_backend_result_confined` on every result before use.
- Verification: `cargo test -p universal-plugin-runtime -p universal-plugin-api
  -p universal-plugin-conformance --locked` and Clippy `-D warnings` on those
  packages pass (recorded in the lane report); `cargo deny check` unaffected
  (no manifest changes).
