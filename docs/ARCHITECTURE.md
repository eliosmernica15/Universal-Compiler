# Architecture

UNIVERSAL is a Rust workspace with one `universal` executable. The CLI and the MCP
stdio adapter (official `rmcp` SDK) call the same application service layer.

## Request flow

1. The CLI parses a command and validates its arguments.
2. `universal-config` validates versioned TOML architecture specs and target combinations.
3. `universal-project` discovers local project evidence, fingerprints files, parses
   TypeScript/TSX syntax and lowers the supported subsets of TypeScript, Python,
   JSDoc-typed JavaScript, Go and Java to the versioned semantic IR (all five frontends
   are partial; other languages are identification-only).
4. `universal-application` creates plans, emits scaffolds and converted multi-file projects
   (TypeScript, Python, JavaScript, Go or Java sources to Python, Rust or Go module targets,
   plus the TypeScript DTO pairs), writes reports, and handles explicitly confirmed
   backup/restore operations.
5. Results use versioned envelopes and include diagnostics where the operation provides them.

A versioned, typed semantic IR with source spans sits between frontends and backends; its
remaining gaps (ownership metadata, richer pattern matching, Map/Set operations beyond
`size`/`has`) are tracked in `implementation/BUILD_PLAN.md`. Tree-sitter syntax facts do
not establish symbol resolution, type correctness, or behavioral
equivalence. Conversion accepts only the documented subsets (see
[`SUPPORTED-MATRIX.md`](SUPPORTED-MATRIX.md) and [`SEMANTIC-COMPATIBILITY.md`](SEMANTIC-COMPATIBILITY.md))
and refuses unsafe constructs.

## Workspace crates

| Crate | Responsibility |
|---|---|
| `universal-core` | Shared serializable models, envelopes, reports, plans, diagnostics, and plugin registry records. |
| `universal-project` | Local project scanning, manifest evidence, fingerprints, Tree-sitter parsing, the TypeScript/Python/JavaScript/Go/Java semantic frontends, and TypeScript DTO extraction. |
| `universal-config` | Strict schema-versioned TOML parsing and supported target validation. |
| `universal-application` | Scaffold, DTO and module generation, plan and output caching (in-memory plus the persistent on-disk module-output cache), reports, output staging, replacement, backup, and restore. |
| `universal-plugin-api` | Experimental compile-time plugin traits, manifests, diagnostic errors, and relative output-path validation. |
| `universal-plugin-runtime` | Process-isolated dynamic plugin store, manifest validation, install/replace/rollback/remove with retained version history, optional digest-pinning trust policy, and the bounded stdio JSON protocol. |
| `universal-plugin-conformance` | Reusable fixture runners for frontend, backend, dependency, validator and provider plugin contracts. |
| `universal-cli` | Command-line interface, interactive scaffold wizard, fixed-command validation, and MCP adapter. |

## Output and process boundaries

New output is generated in a sibling staging directory and published only if its destination
did not already exist. Destructive scaffold replacement and restore require separate typed
confirmations. Conversion inputs are read; generated files are written only beneath the chosen
new destination.

No dependency installation or project lifecycle script is run. Optional validation is limited
to fixed local compiler commands after explicit flags and confirmation; see
[`TOOLCHAINS.md`](TOOLCHAINS.md).

The MCP adapter restricts requested paths to its canonical startup directory. New-output
conversion jobs are disabled by default and require an explicit `--allow-new-output` process
option; arbitrary shell and in-place replacement tools are unavailable. Backup restore is
available only through an expiring, one-time approval that a local interactive CLI user must
grant. Conversion jobs return SEP-2663 tasks to clients that declare the tasks extension, emit
progress notifications when a progress token is supplied, and can elicit missing parameters
through MRTR at protocol `2026-07-28`. The adapter negotiates the official MCP lifecycle with the
SDK and is tested by an independent rmcp client; features not negotiated are reported
explicitly rather than approximated.

Dynamic plugins (language frontend, target backend, dependency mapper, validator) are
dispatched at runtime by the conversion pipeline. They are separate executables speaking a
bounded JSON protocol; no external code is linked into the UNIVERSAL process. This is process
isolation as the invoking user, not an OS sandbox. Framework, build and formatter provider
kinds are manifest/API only, without runtime dispatch. See [`PLUGINS.md`](PLUGINS.md).

## Target design: multi-source, multi-target engine

> **Status: target design, not implemented.** No structure or stage in this section exists
> in this snapshot unless the "Current state" column below says so. Today conversion reads
> one source language per request (the CLI `--source-language` option selects one language at
> a time, and a project with several source languages is refused by default), and module
> conversion accepts `[targets.backend]` with an optional `[targets.shared]` under
> specification schema version 1. The decision record is
> [`ADR 0007`](architecture/decisions/0007-multi-source-project-ir-and-output-list.md).

Intended pipeline:

```text
CLI / MCP / Rust library API
             |
             v
      Application services
             |
             v
Workspace & project discovery -> Project source inventory
             |
             v
Component / package / service graph
             |
             v
Frontend registry (selected by stable language ID)
   /            |               \
  v             v                v
TypeScript     Python           Go / Java / future
   \            |               /
    v           v              v
Language-aware SemanticIr units
(language ID, semantic profile, source spans, module identity)
             |
             v
IR validation + source mapping
             |
             v
ProjectIr assembly / symbol resolution
             |
             v
Project dependency + contract resolver
             |
             v
Compatibility matrix -> deterministic conversion plan
             |
             v
Target registry
   /            |               \
  v             v                v
Python          Rust            Go / future
   \            |               /
    v           v              v
Target-specific lowering / dependency mapping
             |
             v
Independent target project generation
             |
             v
Formatting / static / build validation
             |
             v
Multi-output staging + transaction manager
             |
             v
Atomic publication / recovery / reports
```

Pipeline responsibilities in the target design:

- **Project source inventory:** one typed inventory of every discovered path, with file
  classification and evidence, language groups, components and a project graph. No
  selected file is silently dropped; every unconsumed file is explained.
- **Frontend registry:** descriptors selected by stable language ID and semantic profile.
  Each frontend declares the files it consumed and returns validated IR units.
- **ProjectIr assembly:** validates unit, module and symbol identities, source-span
  ownership and cross-language boundaries. It composes the existing versioned
  `SemanticIr` units instead of flattening them; see ADR 0007.
- **Compatibility matrix and planner:** computes a result for every source group and
  target output pair, then emits a deterministic, previewable plan.
- **Target registry and generation:** each output is lowered, generated and validated
  independently, with its own dependencies, manifest and report.
- **Publication:** all outputs are staged under one root and committed atomically through
  the existing transaction/journal and recovery model.

Crate responsibilities in the target design (current state in the right column):

| Crate | Target responsibility | Current state |
|---|---|---|
| `universal-core` | Project IR types composing `SemanticIrUnit`, target output request schema, capability and status types, versioned serialization contracts. | Semantic IR, plan/report envelopes and plugin registry records exist; `ProjectIr` and the target output schema do not. |
| `universal-project` | One source inventory (components, language groups, file classification, manifest evidence), frontend adapters and source fingerprints. | Discovery and TypeScript/Python/JavaScript/Go/Java frontends exist; `read_module_sources` still returns one language. |
| `universal-config` | Strict parsing of the repeatable output list (schema version 2) with an explicit version 1 adapter. | Schema version 1 with named target roles only. |
| `universal-application` | Analyze, assemble `ProjectIr`, build the compatibility matrix, plan, lower/generate each target, validate, stage and publish. | Plan/generate/stage/publish for existing conversions; module targets are capped at backend plus optional shared. |
| Plugin crates | Multi-source frontend and multi-target backend contracts with host validation and bounds. | Process-isolated runtime for frontend, backend, dependency mapper and validator plugins. |
| `universal-cli`, MCP adapter | Adapters over the same application services, with shared capability data. | Single-source conversions and one or two module targets today. |

None of the target-design rows is a claim of working multi-source or multi-target
conversion. Support status remains in [`SUPPORTED-MATRIX.md`](SUPPORTED-MATRIX.md).
