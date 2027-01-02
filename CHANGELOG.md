# Changelog

## Unreleased

- New bounded semantic frontends for Zig, PHP, VB.NET and Objective-C
  (17 source languages total), each with oracle-backed behavior tests
  against generated Python/Rust/Go and explicit refusals outside the
  documented subsets. `convert --source-language` and the MCP schemas
  accept `zig`, `php`, `vbnet` and `objective-c`.
- New IR `MapGet` node for absent-key map lookup: TypeScript `map.get(k)` and
  Python `dict.get(k)` (single argument) lower to it; Python renders
  `dict.get` and Rust `HashMap::get(..).cloned()` (`Option`), Go refuses
  map/set types as before. Missing keys yield the optional absent value.
  Statement-position TypeScript `map.set(k, v)` lowers to an index
  assignment (Python `m[k] = v`; Rust `insert` for locally created maps
  only — parameter maps stay refused because Rust takes them by value).
  Statement-position `set.add(v)` (TypeScript and Python) lowers to a new
  IR `SetInsert` node with the same local-only Rust rule.
  TypeScript `map.delete(k)`/`set.delete(v)` on identifier receivers lowers
  to a new IR `CollectionDelete` node (boolean result preserved).
  Statement-position `clear()` (TypeScript and Python) lowers to a new IR
  `CollectionClear` node with the same local-only Rust rule.
  Map/set iteration remains refused.

## v0.2.0 (2026-12-23)

- New Java source frontend (classes, enums, fields, methods, constructors, control
  flow, primitives and String) with JDK-oracle behavior tests for Java -> Python,
  Rust and Go; packages, imports, generics, inheritance, interfaces, lambdas,
  arrays, null and exceptions are refused with location diagnostics.
- Ed25519 plugin bundle signing with a trust policy, verified at install and on
  every load, independent of SHA-256 digest pinning.
- Per-file incremental output reuse with dependency-aware invalidation and a
  persistent two-level cache; partial runs are byte-identical to clean builds.
- MCP conversion jobs accept the source language and all four plugin selectors.
- Workspace version aligned to 0.2.0. Release `v0.2.0` published Windows and
  Linux artifacts; the macOS artifact was blocked by repeated GitHub macOS
  runner cancellations (the macOS job has passed in earlier runs).

## v0.1.2 (2026-12-23)

- Published Windows, Linux and macOS release artifacts with CycloneDX SBOMs,
  SHA-256 checksums and GitHub artifact/SBOM attestations.
- Merged the consolidated productionization branch into `main` (PRs #1-#3) after
  cross-platform CI (Windows, Ubuntu, macOS, supply-chain, bounded fuzz smoke).

## Unreleased

### Latest pass: semantic depth, plugin trust, product/CI
- New IR `FloorDivide` and `Contains` nodes (python `//`, membership) with frontend
  lowering and Python/Rust/Go rendering; Python `//` and dict/set membership are
  behavior-tested against real Python.
- TypeScript `Map`/`Set` annotations now resolve, `size`/`has(...)` convert, and empty
  `new Map()`/`new Set()` produce empty expressions; other member operations remain refused.
  Rust renders generic interfaces (`trait Sized<T>` plus an inferred `impl`) and indexes
  strings by code point; number/string truthiness converts in Rust.
- TypeScript→Python division emits an IEEE-faithful helper, so a zero divisor yields
  `Infinity`/`-Infinity`/`NaN` like JavaScript instead of raising.
- Plugin trust policy: optional `.trust.json` pins reviewed bundle digests per plugin id,
  refuses unlisted installs once present, and `verify_installed` re-checks a live bundle.
  Replaced bundles are retained (at most three) in `.versions/<id>/`; `universal plugins
  rollback <id>` restores the newest with a typed confirmation, and a second rollback is
  the undo. Version-history junctions are refused.
- Transaction journal phase writes are atomic replacements, so a swapped symlink at the
  journal path is replaced instead of followed.
- `universal convert --source-language <typescript|javascript|python|go>` (and the wizard
  prompt) selects one built-in frontend for a mixed-language project; the MCP server has
  no override. `validate --run` now also compiles generated Rust module crates and Go
  output published under `shared/`.
- Persistent on-disk module-output cache: the in-memory cache falls back to a bounded,
  integrity-checked disk level (64 entries / 64 MiB), so output reuse survives across
  processes. `universal cache stats|inspect` report it and `cache clear` removes it.
- Test hardening: temp-path helpers in the CLI integration tests and the component test
  suites now include a process-wide atomic counter so coarse clocks cannot collide; new
  property tests cover the YAML subset parser (no panic, flat-mapping round trip, bounded
  nesting depth).

### Conversion
- Added a **Go module target**: TypeScript, JavaScript (JSDoc), Python and Go sources
  convert to a Go package with a small generated runtime, checked integer
  arithmetic, floor/truncating remainder helpers, `panic`/`recover` exceptions,
  switch grouping and pointer-receiver classes.
- Added **Go as a source language** (Tree-sitter Go) and **JavaScript with JSDoc
  types** (`.js`/`.mjs`, including simple arrow functions and nullable types).
  A project mixing source languages is refused by default; the CLI
  `convert --source-language <typescript|javascript|python|go>` option (and the
  wizard prompt) selects one frontend, while the MCP server has no override.
- The Python, Rust and Go backends now handle exceptions (`throw`/`try`/`catch`/
  `finally`), nullable parameters, array length and index reads, grouped switch cases
  and boolean `and`/`or` where the source meaning is preserved; Python renders ordered
  dict/set literals. Rust index assignment and Go maps/optionals beyond parameters are
  still refused.
- Semantic refusals replace silent mistranslation for cases that cannot be preserved:
  non-boolean/collection conditions, operand-returning logic in Rust, sparse arrays,
  default parameters, loose/cross-type equality, object identity, mixed string
  concatenation, string repetition and literal zero divisors.
- Python-source integer and float division now go through checked adapters (a zero
  divisor panics where Python raises); TypeScript/Go keep IEEE semantics.
- Added a **project inventory** (`project-inventory.json`) classifying every source file
  (convertible, resource, manual migration, unsupported, binary) with module and
  dependency graphs, entry points, application roles and explicit non-claims.

### Semantic IR and frontends
- New IR nodes and metadata: floor `Modulo` vs truncating `Remainder`, insertion-ordered
  map/set expressions, `LocalBinding.mutable`, generic interface type parameters and
  bounds, and `Length`. All have serialization, strict reading, validation, source
  spans, renamers and round-trip/tamper tests.
- Stored-IR schema policy: the current schema is accepted, older documents are
  invalidated explicitly and newer ones are rejected.
- Frontend completion: Python `match` (literal patterns), generic functions, classes and
  `Protocol`, `is None`, `len`, map/set literals; TypeScript generic interfaces/classes,
  interface method declarations, member-chain and call-result receivers, C-style `for`
  and compound assignment, tsconfig JSONC evidence with unhonored options refused;
  bounded incremental Tree-sitter parse reuse (`Tree::edit` invalidation).
- Depth guards refuse excessively nested input instead of overflowing the stack.

### Plugins
- Dynamic plugin runtime hardening: bounded line reader, write-stall deadline,
  desync termination, atomic staging, duplicate-ID and symlink rejection, bundle
  SHA-256 in plugin records, conversion provenance, manifests and cache keys.
- Dependency-mapper dispatch (`--dependency-plugin`) and validator dispatch
  (`--validator-plugin`) with host-owned validation and publication policy; provider
  kinds remain manifest/conformance-only by deliberate deferral.
- WASI sandboxing is deferred with a recorded risk decision; native plugins are
  explicitly trusted/unsandboxed.

### CLI and MCP
- One shared support-matrix source of truth for CLI and MCP catalogs; new
  `universal_create_conversion_plan`, `universal_get_validation_results` and
  `universal_get_provenance` MCP tools (36 total); `preview` command, `jobs result`,
  per-command flag validation, richer plan preview and plan/source binding.
- Output-file reuse cache with digest verification, hit/miss reporting and
  `universal cache stats|inspect|clear`.
- Wizard journey fixes and Go target validation coverage.

### Quality and documentation
- A reusable behavior harness that converts through the real CLI, runs the source with
  its official runtime as an oracle and compiles/runs the generated target; Python→Rust,
  TypeScript, nullable, length, Go frontend/backend and JSDoc JavaScript behavior tests plus
  hazard refusals.
- Checked-in fixture families A-F, IR/spec/frontend property tests, five fuzz targets
  (not run on Windows), adversarial and determinism suites, and std-only benchmark
  suites with recorded Windows baselines.
- Added `docs/SEMANTIC-COMPATIBILITY.md`, `docs/THREAT-MODEL.md`,
  `docs/PLUGIN-DEVELOPMENT.md` and the Rust-only/native-dependency audit in
  `docs/RUST-ONLY-IMPLEMENTATION.md`; the supported matrix now separates identified,
  parsed and semantically supported languages.

### Known limits
- General semantics-preserving project conversion across languages is not implemented;
  every advertised pair is partial and refuses unsupported input.
- Toolchain installation is unavailable; no package manager or project script is run.
- Native plugins are not sandboxed; there is no independent security review yet.
- Remote CI has never started a job and no release has been published.

### Earlier unreleased entries

- Added `docs/SEMANTIC-COMPATIBILITY.md` and closed Rust-lowering gaps found by probing:
  indexing, operand-returning logical operators, literal zero divisors, non-`Copy`
  aliasing bindings, numeric/collection conditions and out-of-range integer literals are
  now refused with no published output instead of emitting uncompilable or unfaithful
  Rust. Proven boolean conditions still convert, and `Option` equality and optional
  returns now lower to `is_none()`/`is_some()` and `None`/`Some(..)`.
- Added the indexed checked-in fixture families A-F (TypeScript multi-module, Python
  multi-package, unsupported semantics, frontend plugin, dependency resolver and
  validator) and integration tests that execute generated Python, compile generated
  Rust, or assert structured refusal without publication.
- Added an independent rmcp-client Python-to-Rust MCP acceptance workflow covering discovery,
  analysis, compatibility, planning, tasks with progress, report retrieval, Rust compilation,
  unsupported-source refusal, cancellation, output confinement, approval rejection and restart
  recovery, with checked-in supported and unsupported Python fixtures.
- Reported the Python-to-Rust module subset consistently in CLI compatibility and MCP
  capability/target catalogs, marking semantic conversion as partial rather than absent.
- Added `docs/PLUGIN-DEVELOPMENT.md`, a complete plugin developer guide covering the
  dynamic manifest and wire protocol, host validation, compile-time API examples,
  conformance runners, kind-status matrix, security model and troubleshooting.
- Dispatched installed validator plugins from module conversion (`--validator-plugin`,
  interactive wizard) with read-only bounded staged content, strict host validation of
  paths/severities/codes/bounds, and host-owned publication policy: failed status, error
  severity or an explicit blocking flag prevents publication, while permitted warnings are
  recorded in the result, manifest, provenance, diagnostics and report.
- Dispatched installed dependency-mapper plugins from `universal plan` and module
  conversion (`--dependency-plugin`, interactive wizard), with host validation of
  protocol version, ecosystems, references, duplicates, statuses, package identities,
  version syntax and bounds; accepted mappings are deterministic and appear in plan
  results, conversion results, manifests, provenance, diagnostics and reports.
- Added project analysis, strict versioned TOML specs, deterministic React/TypeScript and
  Python/FastAPI scaffolds, plus bounded TypeScript-interface-to-Pydantic and Rust DTO conversions.
- Added an experimental compile-time plugin API with backend contracts, manifest validation,
  safe generated-path checks, and an independently implemented conformance-test plugin.
- Added a TypeScript exported-interface frontend adapter for in-memory plugin snapshots, with
  focused conformance coverage and bounded parser input.
- Routed React/TypeScript and Python/FastAPI scaffold generation through validated plugin
  backends without changing their generated file sets.
- Added reusable plugin snapshot path/collision validation alongside generated-output checks.
- Expanded independent plugin contract tests to cover explicit unsupported-input errors and
  host rejection of unsafe plugin output paths.
- Added the `universal-plugin-conformance` crate for reusable frontend, backend, dependency, framework, and provider fixture suites.
- Added `plugins info <plugin-id>` to the CLI and `universal_get_plugin_info` to MCP.
- Added an MCP resource template for polling job metadata by ID within the server process.
- Extended the MCP doctor to verify resource-template discovery.
- Added bounded retrieval of cached conversion plans by deterministic plan ID.
- Added a `projects` CLI command to list manifest-backed candidates under a directory.
- Expanded manifest analysis with Cargo/Python dependency inventories, JavaScript package-manager
  and framework evidence, explicit malformed-manifest errors, and bounded Cargo/npm/Yarn/pnpm
  workspace member resolution plus local Cargo and JavaScript dependency edges surfaced through
  CLI and MCP project listings.
- Added manifest-backed root selection and a typed-path fallback to the terminal wizard.
- Expanded doctor/toolchain reporting to probe the planned local compiler and runtime families.
- Added bounded persistent manifest/report history to the shared application service, CLI, and
  read-only MCP tool.
- Included selected plugin-manifest fingerprints and the application version in deterministic
  plan cache keys to prevent stale plan reuse across plugin changes.
- Added bounded in-process DTO extraction and generated-backend caches plus coordinated Pydantic
  and Rust multi-target output from one staged conversion.
- Added syntax-only TypeScript/TSX parsing, planning and report metadata, local toolchain
  inspection, explicitly confirmed fixed-command validation, and output backup/restore.
- Added a bounded MCP stdio adapter that is read-only by default and cross-platform CI/release packaging
  configuration.
- Added opt-in, startup-root-confined DTO conversion jobs with bounded concurrency, polling,
  result retrieval, and cancellation before atomic publication.
- Added bounded MCP request framing, JSON-RPC validation, required initialization lifecycle,
  complete static catalog reads, report/diagnostic access, and a local protocol doctor.
- Added per-file project comparison summaries and a lockfile-derived CycloneDX SBOM command;
  each native release artifact includes the SBOM and its SHA-256 checksum, and is smoke-tested
  through scaffold, output validation, and history after license/security audits, with both
  checksums verified before publishing. Release assets and binary/SBOM pairs are configured for
  pinned GitHub attestations.
- Added strict semantic IR deserialization with round-trip tests, expanded IR nodes (unions,
  intersections, generics, unary/index expressions, assignments, C-style and for-each loops,
  break/continue), and a TypeScript semantic module frontend with real scope resolution.
- Added Python dataclass and Rust module conversion backends for interfaces, aliases, enums, and
  typed functions, with generated Python executed and generated Rust compiled by the test suite.
- Implemented SEP-2663 MCP tasks for conversion jobs, progress notifications, MRTR elicitation
  at protocol `2026-07-28`, task recovery after restart, and independent rmcp-client acceptance
  tests covering discovery, planning, tasks, progress, elicitation, failure, cancellation, and
  restart recovery.
- Added journaled transactions for replacement and restore with `universal recover`, and a
  read-only MCP transaction inspection tool.
- Added the process-isolated dynamic plugin runtime (`universal-plugin-runtime`) with bounded
  JSON-over-stdio protocol, manifest and path validation, timeouts, atomic install/replace/remove,
  a conformance runner, and a fixture plugin exercised end-to-end.
- Added a multi-select conversion wizard with compatibility warnings, explicit dependency
  mapping, plan preview, confirmation, output inspection, and report paths, plus `watch` mode,
  parallel parsing/target generation, and a bounded semantic module IR cache.
- Documented that general multi-language project conversion, toolchain installation, and
  cross-platform CI verification remain incomplete.

## Second development phase

- Added classes, constructors, methods, fields, visibility, inheritance, async functions,
  `await`, try/catch/finally, throw, switch, array/object literals, `new`, conditional
  expressions, lambdas, union/intersection/generic types, unary/index expressions, assignment,
  C-style and for-each loops, and break/continue to the semantic IR with strict
  serialization/deserialization, validation, source spans and round-trip tests.
- Extended the TypeScript semantic frontend with multi-file scope resolution, imported type and
  function resolution, class lowering with `this` parameters, and explicit file/line diagnostics.
- Added multi-file project conversion preserving directory structure: Python packages with
  relative imports and Rust module trees with `lib.rs` and cross-module `use` declarations.
- Added Python class/inheritance/async/exception/switch emission and Rust struct-plus-impl class
  emission, with generated Python executed and generated Rust compiled by the test suite.
- Connected installed dynamic plugins to conversion through the `plugin:<id>` target framework in
  the process-isolated runtime.
- Added workspace-scoped MCP authorization (`.universal/authorization.toml`) for confined
  unattended new-output conversion; destructive approvals remain local-only.
- Added IR deserialization property tests and fixed a staging-name collision race shared by
  concurrent conversions.

## Phase 3

- Added map and set type references to the semantic IR with strict round-trip coverage.
- Added a real Python semantic frontend (in-process Tree-sitter parsing) covering modules,
  imports, typed functions, classes, dataclasses, enums, control flow, collections and
  optionals/unions, with precise rejection of dynamic constructs.
- Added Python → Rust conversion through the shared IR, verified by compiling and running the
  generated Rust alongside the source Python.
- Added semantic refusals for array truthiness, switch fallthrough, Rust field mutation,
  Rust async without a runtime, and ambiguous dataclass inheritance; member assignment now
  reaches the backends.
- Source-language detection now selects the TypeScript or Python frontend and rejects mixed
  projects without an explicit choice.
