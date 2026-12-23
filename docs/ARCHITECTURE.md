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
