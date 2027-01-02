# Supported Matrix

This is the one support-level record for languages, frontends, backends, conversion
pairs, mappings and validation. Per-construct semantic classifications and known
restrictions are recorded in [`SEMANTIC-COMPATIBILITY.md`](SEMANTIC-COMPATIBILITY.md).

Vocabulary used here, from the master plan's status policy:

- **VERIFIED** - an automated acceptance test or a reproducible command exercises the
  claim (each VERIFIED row cites one).
- **PARTIAL** - implemented for a documented subset; unsupported input is refused with
  a diagnostic and nothing is published.
- **IDENTIFIED ONLY** - a manifest or file extension can name the language; it is not
  parsed, analyzed or converted.
- **NOT IMPLEMENTED** - no code exists.

"Generated" means files were emitted and published to a new directory. It does not mean
built, tested, or validated. Nothing here is a claim of general-purpose translation.

## 1. Identified, parsed and semantically supported languages

The `universal languages` command reports the semantic frontends and the recognizable
extensions. Parsing below is a separate axis: only TypeScript/TSX has a public syntax-report
command. Extension-based identification is never presented as parsing or conversion support.

| Language | Identified | Parsed | Semantic frontend | Conversion source | Evidence and limits |
|---|---|---|---|---|---|
| TypeScript / TSX | Yes (`.ts`, `.tsx`) | Yes, Tree-sitter syntax report via `universal parse` | PARTIAL | Yes | `crates/universal-project/tests/frontend_properties.rs` (`typescript_support_profile_is_explicit`); `universal parse <dir> --json` reports only TypeScript/TSX files with `semantic_analysis: false`. Module and DTO frontends are documented in `SEMANTIC-COMPATIBILITY.md`. |
| Python | Yes (`.py`) | Yes, in-process Tree-sitter parse inside the frontend (not the public `parse` command) | PARTIAL | Yes | `frontend_properties.rs::python_support_profile_is_explicit`; behavior in `apps/universal-cli/tests/behavior.rs`. Dynamic constructs are refused with file/line/column. |
| JavaScript | Yes (`.js`, `.jsx`, `.mjs`, `.cjs`) | Only after JSDoc normalization to TypeScript text (`.js`/`.mjs` are conversion inputs) | PARTIAL (JSDoc-typed only) | Yes | `apps/universal-cli/tests/js_frontend.rs::jsdoc_typed_javascript_matches_node_in_python_rust_and_go`; untyped or partially typed JavaScript is refused. |
| Go | Yes (`.go`) | Yes, in-process Tree-sitter parse inside the frontend | PARTIAL | Yes | `apps/universal-cli/tests/go_frontend.rs::go_source_matches_real_go_in_python_rust_and_go`; one package, typed subset. |
| Rust | Yes (`.rs`) | Yes, in-process Tree-sitter parse inside the frontend | PARTIAL | Yes | `apps/universal-cli/tests/rust_frontend.rs::rust_source_matches_real_rustc_in_python_rust_and_go`; `frontend_properties.rs::rust_support_profile_is_explicit`; bounded subset documented in `SEMANTIC-COMPATIBILITY.md` (no macros, generics, impl/traits, match, indexing or attributes). |
| C | Yes (`.c`, `.h`) | Yes, in-process Tree-sitter parse inside the frontend | PARTIAL | Yes | `apps/universal-cli/tests/c_frontend.rs::c_source_matches_generated_python_rust_and_go`; bounded subset (functions, primitives, `const char *`, file-scope consts; no pointers/arrays/structs/macros) documented in the `SEMANTIC-COMPATIBILITY.md` C source section. Only `.c` files are frontend inputs; `.h` files are identified only. |
| C++ | Yes (`.cpp`, `.cc`, `.cxx`, `.hpp`) | Yes, in-process Tree-sitter parse inside the frontend | PARTIAL | Yes | `apps/universal-cli/tests/cpp_frontend.rs::cpp_source_matches_generated_python_rust_and_go`; bounded subset (free functions, primitives, `std::string` by value/`const&`, string concatenation; no classes/namespaces/templates) documented in the `SEMANTIC-COMPATIBILITY.md` C++ section. Only `.cpp`/`.cc`/`.cxx` files are frontend inputs; `.hpp` files are identified only. |
| C# | Yes (`.cs`) | Yes, in-process Tree-sitter parse inside the frontend | PARTIAL | Yes | `apps/universal-cli/tests/csharp_frontend.rs::csharp_source_matches_generated_python_rust_and_go`; bounded subset (static classes/methods, `const` fields, primitives/`string`; no namespaces, instance members, generics or properties) documented in the `SEMANTIC-COMPATIBILITY.md` C# section. |
| Java | Yes (`.java`) | Yes, in-process Tree-sitter parse inside the frontend | PARTIAL | Yes | `apps/universal-cli/tests/java_frontend.rs::java_source_matches_real_java_in_python_rust_and_go`; `frontend_properties.rs::java_support_profile_is_explicit`; bounded subset documented in `SEMANTIC-COMPATIBILITY.md`. |
| Kotlin | Yes (`.kt`, `.kts`) | Yes, in-process Tree-sitter parse inside the frontend | PARTIAL | Yes | `apps/universal-cli/tests/kotlin_frontend.rs::kotlin_source_matches_generated_python_rust_and_go`; bounded subset (top-level functions, `const val`, primitives/`String`/nullable types, integer ranges; no packages/imports, classes, lambdas, generics or string templates) documented in the `SEMANTIC-COMPATIBILITY.md` Kotlin section. |
| Dart | Yes (`.dart`) | Yes, in-process Tree-sitter parse inside the frontend | PARTIAL | Yes | `apps/universal-cli/tests/dart_frontend.rs::dart_source_matches_generated_python_rust_and_go`; bounded subset (top-level functions, `const`, primitives/`String`/nullable types, arrow bodies; no libraries/imports, classes, lambdas, generics or string interpolation) documented in the `SEMANTIC-COMPATIBILITY.md` Dart section. |
| Swift | Yes (`.swift`) | Yes, in-process Tree-sitter parse inside the frontend | PARTIAL | Yes | `apps/universal-cli/tests/swift_frontend.rs::swift_source_matches_generated_python_rust_and_go`; bounded subset (top-level functions, `let` constants, primitives/`String`/optionals, integer ranges; no imports/types, closures, generics, optional binding or string interpolation) documented in the `SEMANTIC-COMPATIBILITY.md` Swift section. |
| Scala | Yes (`.scala`, `.sc`) | Yes, in-process Tree-sitter parse inside the frontend | PARTIAL | Yes | `apps/universal-cli/tests/scala_frontend.rs::scala_source_matches_generated_python_rust_and_go`; bounded subset (single-object functions, `val` constants, primitives/`String`, integer ranges, block tails; no packages/imports, classes, generics, lambdas, pattern matching or interpolation) documented in the `SEMANTIC-COMPATIBILITY.md` Scala section. |
| Zig | Yes (`.zig`) | Yes, in-process Tree-sitter parse inside the frontend | PARTIAL | Yes | `apps/universal-cli/tests/zig_frontend.rs::zig_source_matches_generated_python_rust_and_go`; bounded subset (top-level functions, `const`, primitives/`bool`/`[]const u8`, integer ranges, `@rem`; no structs, comptime, pointers, errors or other `@builtins`) documented in the `SEMANTIC-COMPATIBILITY.md` Zig section. |
| PHP | Yes (`.php`) | Yes, in-process Tree-sitter parse inside the frontend | PARTIAL | Yes | `apps/universal-cli/tests/php_frontend.rs::php_source_matches_generated_python_rust_and_go`; bounded subset (typed top-level functions, `const`, primitives/`string`, inferred locals, ternary; no classes, closures, arrays, interpolation or `echo`) documented in the `SEMANTIC-COMPATIBILITY.md` PHP section. |
| VB.NET | Yes (`.vb`) | Yes, in-process Tree-sitter parse inside the frontend | PARTIAL | Yes | `apps/universal-cli/tests/vbnet_frontend.rs::vbnet_source_matches_generated_python_rust_and_go`; bounded subset (single-Module `Function`s, `Const`, primitives/`String`, inclusive `For`, `Mod`, `If(...)` ternary; no classes, `Sub`s in the subset, generics, lambdas or `Select Case`) documented in the `SEMANTIC-COMPATIBILITY.md` VB.NET section. |
| Objective-C | Yes (`.m`, `.mm`) | Yes, in-process Tree-sitter parse inside the frontend | PARTIAL | Yes | `apps/universal-cli/tests/objc_frontend.rs::objc_source_matches_generated_python_rust_and_go`; bounded subset (file-scope functions, `static const`, primitives/`BOOL`/`NSString *`, ternary; no classes, message sends, blocks, literals, or non-string pointers) documented in the `SEMANTIC-COMPATIBILITY.md` Objective-C section. |

One source language per conversion: a project containing several source languages is
refused by default (`read_module_sources` in `crates/universal-project/src/lib.rs`). The CLI
`convert --source-language <typescript|javascript|python|go|java|rust|c|cpp|csharp|kotlin|dart|swift|scala|zig|php|vbnet|objective-c>` option selects one built-in
frontend and parses only files of that language, so a mixed-language project can be converted
one language at a time; the MCP server has no source-language override. Rust is registered as a
source language in `universal-project` (`read_module_sources` detects `.rs`-only projects) and
selected by `--source-language rust`; `rust_frontend.rs` exercises the same conversion path
through the application API against the rustc oracle.

## 2. Target backends

`universal targets` lists the module conversion targets and the partial structural
pairs; `universal frameworks` lists only scaffold frameworks.

| Target | Kind | Status | Evidence |
|---|---|---|---|
| React + TypeScript scaffold | Scaffold generator | VERIFIED | `universal-application` unit tests `scaffold_publishes_complete_output_and_escapes_generated_json` and `combined_scaffold_generates_every_selected_target`; release smoke test in `.github/workflows/release.yml` (not yet run). |
| Python + FastAPI scaffold | Scaffold generator | VERIFIED | Same scaffold tests; release smoke test (not yet run). |
| Python dataclasses module backend | Module backend | PARTIAL | `apps/universal-cli/tests/ts_behavior.rs`, `fixtures.rs`, `behavior.rs` (generated Python is executed). |
| Rust module backend | Module backend | PARTIAL | `ts_behavior.rs`, `fixtures.rs`, `ownership.rs` (generated Rust is compiled and run). |
| Go module backend | Module backend | PARTIAL | `apps/universal-cli/tests/go_backend.rs`, `go_frontend.rs`, `length.rs` (generated Go is built and run). |
| Pydantic DTO backend | DTO backend | PARTIAL | DTO golden tests in `universal-application`; the Pydantic output is exercised through the DTO conversion tests in `apps/universal-cli/tests/convert.rs`. |
| Rust struct DTO backend | DTO backend | PARTIAL | `apps/universal-cli/tests/validate.rs::validate_detects_generated_dtos_and_compiles_shared_rust_after_confirmation`; DTO golden tests. |
| Coordinated DTO multi-target (Pydantic + Rust shared) | Combined DTO backend | PARTIAL | `apps/universal-cli/tests/convert.rs::convert_command_generates_both_selected_dto_targets`; one staged publish and combined report. |
| Dynamic plugin backend (`framework = "plugin:<id>"`) | Process-isolated backend | EXPERIMENTAL | `apps/universal-cli/tests/plugin_runtime.rs::backend_plugin_output_is_validated_before_publication`; fixture plugin end to end. |

## 3. Conversion pairs and exact supported subsets

The pair list is the same one the CLI (`universal targets`) and every MCP catalog
report, produced by one shared function in `apps/universal-cli/src/main.rs`. All pairs
are PARTIAL. A pair converts only its documented subset; unsupported input is refused
with a diagnostic and no output is published.

### DTO pairs (TypeScript exported interfaces)

| Source → target | Supported subset | Refused |
|---|---|---|
| TypeScript interfaces → Python Pydantic | Exported interfaces with `string`, `number`, `boolean`, primitive arrays, optional properties, unions of a supported type with `null`/`undefined`, and same-file or uniquely resolved named relative-import references. | Unresolved/ambiguous/package imports, other unions, non-property members, unsupported identifiers, syntax errors in any scanned declaration file. |
| TypeScript interfaces → Rust structs | The same source subset, mapped to `String`/`f64`/`bool`/`Vec<T>`/`Option<T>`/structs. Array-indirected recursion is supported. | By-value recursive type cycles, Rust-unrepresentable identifiers, the same import and syntax refusals. |

Both DTO pairs are documented in [`PROJECT-SPEC.md`](PROJECT-SPEC.md) and ADR
`docs/architecture/decisions/0004-bounded-typescript-dto-slices.md`. The Rust DTO output
is a standalone `models.rs`; the product compiles it only through the explicit
`validate --run` command, while tests compile it automatically.

### Module pairs (semantic IR)

| Source → target | Supported subset |
|---|---|
| TypeScript modules → Python dataclasses | `SEMANTIC-COMPATIBILITY.md` columns TS-Py; behavior in `ts_behavior.rs`, `ts_async.rs`, `ts_nullable.rs`, `length.rs`. |
| TypeScript modules → Rust module | Columns TS-Rs; `ts_behavior.rs`, `ts_nullable.rs`, `ownership.rs`, `length.rs`. |
| TypeScript modules → Go module | Go target section; `go_backend.rs`, `length.rs`. |
| Python modules → Rust module | Columns Py-Rs; `apps/universal-cli/tests/behavior.rs`. |
| Python modules → Go module | Go target section; `go_backend.rs::python_app_converted_to_go_matches_python`. |
| Python modules → Python dataclasses | Identity lowering through the shared IR; generated Python is executed against the original in `behavior.rs::python_to_python_preserves_behavior`. |
| JavaScript (JSDoc) modules → Python dataclasses | JavaScript source section; `js_frontend.rs`. |
| JavaScript (JSDoc) modules → Rust module | `js_frontend.rs`. |
| JavaScript (JSDoc) modules → Go module | `js_frontend.rs`. |
| Go modules → Python dataclasses | Go source section; `go_frontend.rs`. |
| Go modules → Rust module | `go_frontend.rs`. |
| Go modules → Go module | `go_frontend.rs` (round trip through the same IR). |
| Java modules → Python dataclasses | Java source section; `java_frontend.rs`. |
| Java modules → Rust module | Java source section; `java_frontend.rs`. |
| Java modules → Go module | Java source section; `java_frontend.rs`. |
| Rust modules → Python dataclasses | Rust source section; `rust_frontend.rs`. |
| Rust modules → Rust module | Rust source section; `rust_frontend.rs` (round trip through the same IR). |
| Rust modules → Go module | Rust source section; `rust_frontend.rs` (guarded on a Go toolchain). |
| C modules → Python dataclasses | C source section; `c_frontend.rs`. |
| C modules → Rust module | `c_frontend.rs`. |
| C modules → Go module | `c_frontend.rs`. |
| C++ modules → Python dataclasses | C++ source section; `cpp_frontend.rs`. |
| C++ modules → Rust module | `cpp_frontend.rs`. |
| C++ modules → Go module | `cpp_frontend.rs`. |
| C# modules → Python dataclasses | C# source section; `csharp_frontend.rs`. |
| C# modules → Rust module | `csharp_frontend.rs`. |
| C# modules → Go module | `csharp_frontend.rs`. |
| Kotlin modules → Python dataclasses | Kotlin source section; `kotlin_frontend.rs`. |
| Kotlin modules → Rust module | `kotlin_frontend.rs`. |
| Kotlin modules → Go module | `kotlin_frontend.rs`. |
| Dart modules → Python dataclasses | Dart source section; `dart_frontend.rs`. |
| Dart modules → Rust module | `dart_frontend.rs`. |
| Dart modules → Go module | `dart_frontend.rs`. |
| Swift modules → Python dataclasses | Swift source section; `swift_frontend.rs`. |
| Swift modules → Rust module | `swift_frontend.rs`. |
| Swift modules → Go module | `swift_frontend.rs`. |
| Scala modules → Python dataclasses | Scala source section; `scala_frontend.rs`. |
| Scala modules → Rust module | `scala_frontend.rs`. |
| Scala modules → Go module | `scala_frontend.rs`. |
| Zig modules → Python dataclasses | Zig source section; `zig_frontend.rs`. |
| Zig modules → Rust module | `zig_frontend.rs`. |
| Zig modules → Go module | `zig_frontend.rs`. |
| PHP modules → Python dataclasses | PHP source section; `php_frontend.rs`. |
| PHP modules → Rust module | `php_frontend.rs`. |
| PHP modules → Go module | `php_frontend.rs`. |
| VB.NET modules → Python dataclasses | VB.NET source section; `vbnet_frontend.rs`. |
| VB.NET modules → Rust module | `vbnet_frontend.rs`. |
| VB.NET modules → Go module | `vbnet_frontend.rs`. |
| Objective-C modules → Python dataclasses | Objective-C source section; `objc_frontend.rs`. |
| Objective-C modules → Rust module | `objc_frontend.rs`. |
| Objective-C modules → Go module | `objc_frontend.rs`. |

The per-construct columns, restrictions (`R`), rejections (`X`) and missing support
(`N`) are authoritative in [`SEMANTIC-COMPATIBILITY.md`](SEMANTIC-COMPATIBILITY.md).

## 4. IR feature support

The semantic IR is versioned (`SEMANTIC_IR_SCHEMA_VERSION = 1`,
`SEMANTIC_IR_VERSION = "1.0"`) with strict deserialization, structural validation and
source spans (`crates/universal-core/src/semantic_ir.rs`).

| IR area | Status | Notes |
|---|---|---|
| Modules, declarations (function, variable, type/struct/enum/alias, class, interface) | VERIFIED | `universal-core` tests `round_trips_structured_ir_through_json`, `rejects_malformed_or_unknown_ir_fields`, `validates_structured_ir_without_source_compilation`. |
| Types (primitives, named, array, optional, tuple, function, union, intersection, generic, map, set) | VERIFIED | `round_trips_extended_type_expression_and_statement_nodes`, `round_trips_ordered_map_and_set_expressions_strictly`; map/set are type references, not member operations. |
| Expressions (literal, identifier, call, binary, member, unary, index, await, length, contains, floor-divide, array, object, map, set, new, conditional, lambda) | VERIFIED | Same round-trip/strict-reader tests; frontend lowering is per-language and partial. |
| Statements (block, let, expression, return, if, while, assignment, for, for-each, throw, try, switch, break, continue) | VERIFIED | Same round-trip/strict-reader tests. |
| Operator meaning (`Modulo` floor vs `Remainder` truncating) | VERIFIED | Behavior tests against Python, Node and Go (`SEMANTIC-COMPATIBILITY.md`). |
| Source spans and source map | VERIFIED | `universal-core` `source_map_lists_every_identified_node_with_its_span`; `frontend_properties.rs::frontend_source_maps_stay_inside_their_sources`. |
| Local mutability metadata | VERIFIED | `frontend_properties.rs::local_mutability_is_recorded_from_source_declarations`; consumed in `ownership.rs`. |
| Type parameters and bounds (functions, classes, interfaces) | VERIFIED | `frontend_properties.rs` generic tests; rendering differs by target (see below). |
| Stored-IR schema policy | VERIFIED | Current schema accepted, older invalidated, newer rejected (`stored_ir_policy_applies_to_frontend_output`). |
| Ownership / mutability beyond local bindings | NOT IMPLEMENTED | Move checking exists in the Rust backend; no full ownership metadata in IR. |
| TypeScript `new Map`/`new Set` member operations | PARTIAL | `size` and `has(...)` lower to `length`/`contains` (behavior-tested against Node; Go refuses `has` because its map/set types are not represented); `get`/`set`/`add`/`delete`/`clear`, iteration and indexing are refused because the IR cannot represent them. |
| Pattern matching beyond literal switch cases | NOT IMPLEMENTED | Python literal `match` lowers to `Switch`; richer patterns are refused. |

## 5. Framework mappings

Framework **detection** is not framework **conversion**. Only the two scaffold
frameworks generate code.

| Framework | Evidence | Can generate? |
|---|---|---|
| React (TypeScript frontend scaffold) | `package.json` dependency detection plus scaffold target | Yes (`react` + `typescript`) |
| FastAPI (Python backend scaffold) | dependency detection plus scaffold target | Yes (`fastapi` + `python`) |
| Next.js, Vue, Nuxt, Svelte, SvelteKit, Angular, Astro, Express, Fastify, NestJS | `package.json` dependency detection only (`crates/universal-project/src/lib.rs`) | No - reported as evidence, never converted |

Framework plugins (`framework_frontend`) are manifest/conformance-only: no product
pipeline dispatches them (`PLUGINS.md`).

## 6. Dependency mappings

`map_dependencies` in `crates/universal-application/src/dependency_mapping.rs` is an
explicit table; a dependency is never silently substituted. Each row has a `resolution`
(`direct`, `adapter`, `manual`, `unsupported`) and a derived `status` (`exact`,
`compatible`, `partial`, `unavailable`). Same-ecosystem dependencies are `direct`; unknown
cross-ecosystem ones become `manual`; packages with no faithful equivalent are `unsupported`.
Nothing is installed or executed.

| Source ecosystem | Package | Target ecosystem | Target | Equivalence |
|---|---|---|---|---|
| npm | express | pip | fastapi | adapter (`compatible`) |
| npm | fastify | pip | fastapi | adapter |
| npm | zod | pip | pydantic | adapter |
| npm | axios | pip | httpx | adapter |
| npm | jest | pip | pytest | adapter |
| npm | react | pip | - | unsupported |
| npm | lodash | pip | - | manual |
| npm | express | cargo | axum | adapter |
| npm | zod | cargo | serde | adapter |
| npm | axios | cargo | reqwest | adapter |
| npm | react | cargo | - | unsupported |
| pip | fastapi | cargo | axum | adapter |
| pip | pydantic | cargo | serde | adapter |
| cargo | serde | pip | pydantic | adapter |
| cargo | axum | pip | fastapi | adapter |

An installed `dependency_mapper` plugin can contribute validated mappings over this
table (`--dependency-plugin`, interactive wizard); conflicts with a concrete built-in
target are warnings. Mappings appear in plan and conversion results, manifests,
provenance, diagnostics and reports; they never change what is installed because
nothing is installed.

## 7. Build-validation support

`universal validate <output> --run --allow-execution --confirm
UNIVERSAL-VALIDATE-CONFIRMED` is the only product path that runs toolchain commands.
Application tests, project scripts, installs and package managers are never run.

| Detected output | Fixed command | Covered by `validate --run` |
|---|---|---|
| Frontend scaffold (`frontend/package.json`) | `tsc --noEmit -p tsconfig.json` | Yes |
| Rust DTO model (`backend/models.rs`, `shared/models.rs`) | `rustc --edition=2021 --crate-type=lib --emit=metadata ... --error-format=json` | Yes |
| Rust module crate (`backend/Cargo.toml`, `backend/lib.rs`) | `rustc --edition=2021 --crate-type=lib ... backend/lib.rs` | Yes (`validate_compiles_generated_rust_module_crate`) |
| Python backend (`backend/pyproject.toml` or `backend/models.py`) | `python -I -B -c <fixed ast.parse check>` | Yes |
| Go backend (`backend/go.mod`) | `go build ./...` | Yes |

Execution policy (exact executable, structured argv, allowlisted environment,
300-second timeout, process-tree termination, 256 KiB output caps, parsed diagnostics)
is documented in [`TOOLCHAINS.md`](TOOLCHAINS.md). `test_status` is always `not-run`.
The Go check is selected from `backend/go.mod` and from Go output published under
`shared/` (`validate_builds_go_output_published_under_shared`). The Rust check covers
DTO `models.rs` files and generated Rust module crates.

## 8. Behavior-test evidence

For module conversion, every positive claim above runs the source with its official
runtime as an oracle and runs/compiles the generated target with the real toolchain.
DTO evidence is golden-output plus compilation, not behavior comparison.

| Pair | Positive evidence | Negative (refusal) evidence |
|---|---|---|
| Python → Rust | `behavior.rs` (loops, recursion, strings, classes, enums, protocols, generics, exceptions, dataclasses) | `behavior.rs::python_hazards_are_refused_and_publish_nothing`, `ownership.rs` |
| TypeScript → Python / Rust | `ts_behavior.rs`, `ts_async.rs`, `ts_nullable.rs`, `length.rs` | `ts_behavior.rs` refusal tests, `typescript_unsupported` fixture |
| TypeScript → Go | `go_backend.rs`, `length.rs` | `go_backend.rs::go_backend_refuses_unpreservable_code_without_publishing` |
| Python → Go | `go_backend.rs::python_app_converted_to_go_matches_python` | `go_backend.rs` refusal tests |
| JavaScript (JSDoc) → Python / Rust / Go | `js_frontend.rs` | `js_frontend.rs::untyped_or_partially_typed_javascript_is_refused_without_output` |
| Go → Python / Rust / Go | `go_frontend.rs` | `go_frontend.rs::go_constructs_with_different_meaning_are_refused_without_output` |
| Java → Python / Rust / Go | `java_frontend.rs::java_source_matches_real_java_in_python_rust_and_go` | `java_frontend.rs::java_constructs_outside_the_subset_are_refused_without_output`, `refusals_report_file_line_and_column` |
| Rust → Python / Rust / Go | `rust_frontend.rs::rust_source_matches_real_rustc_in_python_rust_and_go`, `rust_frontend.rs::rust_option_values_convert_to_python_and_rust` | `rust_frontend.rs::rust_constructs_outside_the_subset_are_refused_without_output`, `refusals_report_file_line_and_column` |
| DTO pairs | DTO golden tests; Rust DTO compile in `validate.rs` | DTO unsupported-block tests |
| Checked-in fixture families A-F | `fixtures.rs` (A/B), plugin fixtures (D/E/F) | `fixtures.rs::unsupported_semantics_fixture_refuses_without_publishing` |

Behavior tests that need an external runtime (`node`, `python`, `go`, `rustc`) skip
with a printed notice when it is absent; a skipped test is not evidence.

## 9. Other product capabilities

| Capability | Status | Notes and evidence |
|---|---|---|
| Replacement, backup and restore | PARTIAL | Scaffold/output replacement and restore need explicit destructive flags plus exact typed confirmations; publishes are journaled and `universal recover` can inspect/roll back/complete them (`apps/universal-cli/tests/recover.rs`). Git worktree transactions and in-place source editing are unavailable. |
| Persisted job, approval and recovery state | PARTIAL | Workspace-scoped MCP job records survive restarts; restore approval is expiring, one-time and action/target-bound, granted only from a local interactive terminal (`mcp_jobs.rs`). |
| Operation reports and provenance | VERIFIED for scaffold, DTO and module operations | Deterministic manifest, diagnostics, provenance, Markdown report and (for project conversion) `project-inventory.json`; `determinism.rs::repeated_conversions_are_byte_identical_and_cache_status_is_reported`. |
| Locked dependency SBOM | VERIFIED | `sbom.rs::sbom_command_emits_a_closed_cyclonedx_dependency_graph`; CycloneDX 1.5 from the embedded lockfile, not a per-platform binary SBOM. |
| Plugin registry | PARTIAL | `universal plugins` lists five built-in records plus installed dynamic plugins; install/replace/remove/rollback are local CLI operations with typed confirmations, and MCP can list and inspect but not change or run plugins. |
| MCP server | PARTIAL | 38 tools, static resources, workflow prompts, SEP-2663 tasks, progress, MRTR elicitation, workspace authorization and independent rmcp-client tests. Destructive operations stay local; no coding-agent integration test. |
| Multi-language source inventory | IMPLEMENTED, TESTED | `universal inventory` and `universal_get_project_inventory` report components, language groups, per-file classification, dependencies, contracts and a deterministic fingerprint; mixed projects keep independent groups. Evidence: `universal-project/tests/inventory.rs` acceptance fixture. |
| Multi-target fan-out (schema v2) | IMPLEMENTED, TESTED | A v2 spec with any positive number of `[[outputs]]` (resource-capped at 32) generates that many independent target projects from one analysis with atomic publication; v1 backend/shared specs keep working. Evidence: `apps/universal-cli/tests/multi_output.rs`. |
| Mixed-source conversion | PARTIAL | TypeScript+Python (and other supported groups) convert per language group into confined subprojects under each target directory; boundaries preserved, cross-language calls not merged. Untested pairs are refused by the N x M preflight. Evidence: `multi_output.rs::mixed_*`. |
| N x M compatibility matrix | IMPLEMENTED, TESTED | `universal compatibility --inventory ... --targets ...` and `universal_get_compatibility_matrix` compute per-cell statuses from registered capabilities and behavior-evidence pairs; fail-closed preflight. Evidence: `compatibility.rs` unit tests, `inventory_compat.rs`. |
| Toolchain installation | NOT IMPLEMENTED (UNAVAILABLE) | `universal toolchains install` fails closed; owner action documented in `TOOLCHAINS.md`. |
| Output-file reuse | IMPLEMENTED, TESTED | Bounded in-memory target-output cache backed by a persistent on-disk module-output cache (64 entries / 64 MiB), with digest verification; determinism tests prove a hit publishes byte-identical output and that reuse works across processes. `universal cache stats\|inspect` report both levels. |
| Coding-agent MCP integration | NOT IMPLEMENTED | Environment-blocked; the independent rmcp client is the current independent evidence. |

## 10. Platform limitations

- This snapshot's complete baseline is Windows (MSVC) with Rust 1.99.1, Node 24.22.2,
  Python 3.11.9 and Go 1.27.5: 385 tests, 0 failures, fmt/check/Clippy/`cargo deny`/
  `cargo audit` clean (see `docs/implementation/BUILD_PLAN.md`).
- Earlier Linux checkpoints (Rust 1.97.0) passed 165 tests at the first baseline and 179
  later; Linux and macOS have not been verified at this exact snapshot.
- Remote GitHub Actions has never started a job for this repository (runner/billing
  blocker); CI results are unverified, not green.
- Xcode tooling is macOS-only and is reported as `platform-unavailable` elsewhere.
- The Unix process-group termination path and the Windows FFI helpers are
  platform-specific; only the Windows build is exercised here.
- `cargo-fuzz` needs nightly and a Unix-like environment: the five fuzz targets exist
  but were not run on Windows. Property tests (proptest) are the executed substitute,
  not an equivalent one.
- No tagged release exists; release artifacts, checksums and attestations are
  configured but unexercised.
