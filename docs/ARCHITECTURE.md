# Architecture

UNIVERSAL is a Rust workspace with one `universal` executable. The CLI and the partial MCP
stdio adapter call the same application service layer.

## Request flow

1. The CLI parses a command and validates its arguments.
2. `universal-config` validates versioned TOML architecture specs and target combinations.
3. `universal-project` discovers local project evidence, fingerprints files, parses TypeScript
   and TSX syntax, and extracts the currently supported DTO subset.
4. `universal-application` creates plans, emits scaffolds or DTO files, writes reports, and
   handles explicitly confirmed backup/restore operations.
5. Results use versioned envelopes and include diagnostics where the operation provides them.

The current IR is a planning/reporting structure, not a general language-neutral semantic IR.
Tree-sitter syntax facts do not establish symbol resolution, type correctness, or behavioral
equivalence. The DTO lowering only accepts the documented subset in
[`PROJECT-SPEC.md`](PROJECT-SPEC.md).

## Workspace crates

| Crate | Responsibility |
|---|---|
| `universal-core` | Shared serializable models, envelopes, reports, plans, diagnostics, and plugin registry records. |
| `universal-project` | Local project scanning, manifest evidence, fingerprints, Tree-sitter parsing, and TypeScript DTO extraction. |
| `universal-config` | Strict schema-versioned TOML parsing and supported target validation. |
| `universal-application` | Scaffold and DTO generation, plan caching, reports, output staging, replacement, backup, and restore. |
| `universal-plugin-api` | Experimental compile-time plugin traits, manifests, diagnostic errors, and relative output-path validation. |
| `universal-plugin-runtime` | Process-isolated dynamic plugin store, manifest validation, install/remove, and the bounded stdio JSON protocol. |
| `universal-cli` | Command-line interface, interactive scaffold wizard, fixed-command validation, and partial MCP adapter. |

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

The Pydantic DTO backend implements the experimental target-backend contract. The TypeScript
frontend and scaffold generators have not yet been migrated, and registry records remain
separate from trait manifests. Dynamic plugins are separate executables speaking a bounded JSON
protocol; no external code is linked into the UNIVERSAL process. See [`PLUGINS.md`](PLUGINS.md).
