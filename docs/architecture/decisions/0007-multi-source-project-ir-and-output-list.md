# ADR 0007: Multi-Source Project IR and a Repeatable Output List

## Status

Accepted (2026-12-23) as the architectural direction for the multi-source,
multi-target engine. This is a decision record: nothing described here is
implemented in this checkpoint. Current capabilities remain those recorded in
[`SUPPORTED-MATRIX.md`](../../SUPPORTED-MATRIX.md).

## Context

- Conversion is single-source-language per request. `read_module_sources` in
  `crates/universal-project/src/lib.rs` returns one `SourceLanguage` with its files and
  refuses a project containing more than one supported language group. The CLI
  `--source-language` option only filters one language at a time; it does not combine
  language groups into one project.
- Module conversion accepts at most two targets. `ModuleTarget::targets_from_spec` in
  `crates/universal-application/src/module_conversion.rs` accepts `[targets.backend]`
  with an optional `[targets.shared]` (1..=2 roles).
- The TOML specification (`universal-config`) is schema version 1: a `targets` map of
  named architecture roles, each with `language`, optional `framework` and optional
  `platform`.
- The semantic IR is versioned (`SEMANTIC_IR_SCHEMA_VERSION = 1`), strictly
  deserialized, span-carrying and already has a stored-document policy: the current
  schema is read, an older one is invalidated explicitly and a newer one is rejected.
- The owner's master plan (`UNIVERSAL_MULTI_SOURCE_MULTI_TARGET_RUST_COMPILER_ENGINE_MASTER_PROMPT.md`,
  sections 3, 4, 7 and 8) requires one project inventory, one frontend registry, one
  validated project representation and an arbitrary number of independently configured
  outputs, while keeping the existing working implementation.

## Decision

### 1. `ProjectIr` composes `SemanticIr`; it does not replace it

`ProjectIr` is a project-level container. Every language/module frontend result becomes
a `SemanticIrUnit` carrying:

- a stable unit ID;
- language ID and semantic profile;
- frontend ID and version;
- component ID and module identity;
- the source file IDs and the existing versioned `SemanticIr` with its spans.

Language identity, semantic profile, source spans and module identity are retained per
unit through planning and lowering; they are never collapsed into one "project
language". Project-level structures (symbol index, component/module/dependency graph,
contracts, resources, configuration inventory, project source map, feature evidence,
diagnostics) sit beside the units and reference them only through stable IDs, never
through names alone. Two components that both declare `User` or `main` are distinct
symbols unless resolution evidence says otherwise.

### 2. Frontends are selected by stable language ID

A frontend registry maps stable language IDs (for example `typescript`, `javascript`,
`python`, `go`, `java`) to descriptors and frontend implementations. JavaScript and
TypeScript remain distinct IDs even though the JavaScript frontend normalizes through
TypeScript lowering. CLI-specific matches are not the registry. A registry entry
records capabilities and status; it is not a support claim.

### 3. Outputs are a repeatable list (spec schema version 2)

Schema version 2 replaces the fixed conversion roles with `[[outputs]]`, a non-empty
list. Each output has a unique stable ID, target language, optional target
profile/framework/platform, target-specific options and a safe relative output
directory. Any positive number of outputs is allowed up to a documented resource
ceiling. Duplicate IDs, duplicate or case-insensitively colliding directories, path
escapes and unsupported combinations are rejected before generation. A resource cap is
a resource limit, not a semantic two-target restriction.

`[targets.backend]`/`[targets.shared]` version 1 conversion specifications keep working
through an explicit adapter that maps the roles to output entries with the existing
directory layout and behavior. Scaffold roles (`frontend`, `backend`, ...) keep version
1 semantics; they are not forced into the conversion output model.

### 4. Compatibility and migration policy

- Version 1 specifications are still parsed by the version 1 parser and adapted; they
  are never rewritten on disk. Version 2 specifications are parsed strictly. Unknown
  fields and roles are rejected in both.
- Persisted IR, plans and caches are schema-versioned. The current schema is read;
  older data is migrated only through an explicit, tested, lossless migration,
  otherwise it is invalidated explicitly (discarded with a reported reason) or
  rejected. Newer data is rejected with a clear error. Stored data is never silently
  reinterpreted as a different schema.
- `ProjectIr` has its own schema version and records the `SemanticIr` schema version of
  every unit.
- Cached plans remain revalidated against a freshly computed deterministic plan before
  reuse.

### 5. Fail-closed default

If any selected source group cannot be semantically analyzed, or any selected output
cannot be planned, the default conversion publishes nothing. A partial result is
published only when the user explicitly selects a documented partial mode, and the
report must make the incompleteness unmistakable. A target is never reported as
successful merely because its files were written or parsed.

### 6. Atomic multi-output publication

All selected outputs are generated into one staged root, each target confined to its
own subdirectory. Paths, manifests, hashes and required validators are checked before
publication. The complete staged result is then committed through the existing
transaction/journal infrastructure to a previously nonexistent destination. If a
mandatory target fails, staging is discarded and nothing is published. Per-target
publication is not the default.

### 7. Bounded resource limits

Output count, files and bytes per output and in total, IR payload size, plugin message
size, concurrency and execution time are explicitly bounded and cancellable. Limits are
configurable within a documented ceiling. Exceeding a limit is a structured preflight
refusal, not a truncated conversion.

### 8. Honest support-status vocabulary

Statuses keep the existing vocabulary: `IDENTIFIED`, `PARSED`, `SEMANTIC`, `PARTIAL`,
`EXPERIMENTAL`, `VERIFIED`, `UNSUPPORTED`, `BLOCKED`, `NOT IMPLEMENTED`; target
execution records use `PENDING` through `VERIFIED` plus `PARTIAL`, `REFUSED`, `FAILED`
and `CANCELLED`. `VERIFIED` requires automated acceptance evidence or a reproducible
recorded command. A frontend plus a backend does not make every pair verified, and a
registry entry is not a capability.

## Alternatives considered

- **Keep the single-language pipeline and run it once per source language.** Rejected:
  it repeats analysis, cannot produce one coherent multi-source project model or a
  single multi-source-to-one-target plan, and loses cross-language symbol and contract
  context.
- **Flatten all languages into one `SemanticIr`.** Rejected: it erases language identity
  and semantic profiles, invites namespace collisions and contradicts the rule that
  language differences stay visible.
- **Replace `SemanticIr` with a brand-new project IR.** Rejected: the existing IR is
  versioned, validated and already consumed by frontends and backends; replacing it
  discards working code and breaks stored data for no architectural gain.
- **Keep schema version 1 and overload role names with repeated targets.** Rejected:
  roles are scaffold semantics, a map cannot express duplicate IDs or ordering, and
  overloading them would silently change existing meanings. A new version with an
  explicit adapter keeps old specifications working.
- **Allow per-target publication by default.** Rejected: a failed target would leave a
  misleading half-published multi-output result.
- **Raise the hardcoded limit from two to three or four.** Rejected: that is still an
  arbitrary constant; the limit must be a resource policy, not a fixed role count.

## Consequences

- One source analysis can feed many independently configured outputs, and one target
  can consume several language units.
- Existing version 1 specifications, stored data and single-language conversions keep
  their current behavior; the adapter must be covered by regression tests for every
  existing conversion path.
- The cost is a larger validated project representation (cross-component symbol
  resolution, stable IDs, source maps), a second specification schema to maintain until
  version 1 is deprecated, and more complex transactional staging.
- Exact `ProjectIr` fields, target descriptor fields, resource-limit defaults and the
  version 1 deprecation date are deliberately left to later milestones. This record
  fixes structure and policy, not numbers.
