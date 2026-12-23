# UNIVERSAL

UNIVERSAL is a local, terminal-first Rust project analysis and deterministic scaffold/conversion tool.
It does not contain an AI model and does not send source code to hosted services.

> **Current status:** early implementation. Project discovery, versioned TOML spec validation,
> React + TypeScript and Python + FastAPI scaffolds, bounded TypeScript DTO conversion to
> Pydantic and Rust structs, multi-file module conversion from TypeScript, Python, JSDoc-typed
> JavaScript and Go sources to Python dataclasses, Rust modules and Go packages, an rmcp-based
> MCP stdio server with SEP-2663 tasks, progress, elicitation, external-client acceptance tests
> and workspace-scoped authorization, journaled transactions with recovery, and a
> process-isolated dynamic plugin runtime that can participate in conversion are implemented.
> Partial semantic frontends for TypeScript, Python, JSDoc-typed JavaScript and Go lower a typed
> subset into the shared IR, and the Python, Rust and Go backends are verified against the
> original source and the generated program side by side. Every conversion pair is partial and
> refuses unsupported input; general, semantics-preserving project-wide conversion across all
> languages is not implemented. Other languages are identified from manifests and extensions
> only. GitHub Actions CI has never started a job for this repository (runner/billing blocker),
> and no release has been published.

## Build and run

Requires Rust stable (MSRV 1.90).

```powershell
cargo build --workspace
cargo run -- analyze .
cargo run -- --help
```

Running `universal` without arguments starts a terminal wizard. It discovers manifest-backed
project roots, lets you choose a nested project or enter a local path, and can analyze, convert
or scaffold the selection. It never runs project build scripts.

## Common commands

```text
universal
universal init [path] [--editor]
universal analyze [path] [--json]
universal projects [path] [--json]
universal parse [path] [--json]
universal languages | targets | frameworks
universal plugins [info <plugin-id>]
universal plugins install <bundle-path> [--allow-destructive --confirm UNIVERSAL-PLUGIN-REPLACE-CONFIRMED]
universal plugins remove <plugin-id> --allow-destructive --confirm UNIVERSAL-PLUGIN-REMOVE-CONFIRMED
universal plugins rollback <plugin-id> --allow-destructive --confirm UNIVERSAL-PLUGIN-ROLLBACK-CONFIRMED
universal plugins conformance <plugin-id>
universal compare <path-a> <path-b> [--json]
universal compatibility <source> <target>
universal spec validate <file> [--json]
universal plan [path] --spec <file> [--json]
universal preview [path] --spec <file> [--json]
universal watch [path] --spec <file> [--once] [--json]
universal convert [path] --spec <file> [--output <new-path>] [--source-language <typescript|javascript|python|go>] [--frontend-plugin <id>] [--dependency-plugin <id>] [--validator-plugin <id>] [--json]
universal validate <output-path> [--json]
universal validate <output-path> --run --allow-execution --confirm UNIVERSAL-VALIDATE-CONFIRMED
universal replace <output-path> --spec <file> --allow-destructive --confirm <text>
universal backups [directory]
universal recover [directory] [--run --confirm UNIVERSAL-RECOVER-CONFIRMED] [--json]
universal history [directory]
universal report [path] [--json]
universal jobs list|status|result|cancel
universal approve <challenge-id>
universal restore <backup-path> --destination <path> --allow-destructive --confirm <text>
universal doctor [--json]
universal toolchains list | toolchains doctor
universal cache stats | cache inspect | cache clear --confirm UNIVERSAL-CACHE-CLEAR-CONFIRMED
universal mcp --stdio
universal mcp --stdio --allow-new-output
universal mcp --doctor [--json]
universal sbom
universal version | license-report
```

`init` creates `universal.project.toml` in an existing directory and refuses to overwrite an
existing file. `convert` creates a new sibling output directory by default, or accepts a new
destination via `--output`. In addition to scaffolds, it converts the bounded DTO pair and the
partial module pairs described in [docs/PROJECT-SPEC.md](docs/PROJECT-SPEC.md) and
[docs/SUPPORTED-MATRIX.md](docs/SUPPORTED-MATRIX.md). It does not translate arbitrary business
logic.

## Current scaffold targets

- Frontend: React + TypeScript for web.
- Backend: Python + FastAPI for server.
- These may be requested separately or together in the structured spec.
- TypeScript interface → Pydantic DTO / Rust struct and module conversions are partial;
  unsupported constructs block conversion with a diagnostic and publish nothing.

See [installation](docs/INSTALL.md), [docs/SUPPORTED-MATRIX.md](docs/SUPPORTED-MATRIX.md),
[docs/CLI.md](docs/CLI.md), [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md),
[docs/PLUGINS.md](docs/PLUGINS.md), and [docs/MCP.md](docs/MCP.md) for precise behavior.

## Safety and license policy

Project analysis ignores common generated/dependency directories and does not follow symlinks.
MCP analysis is restricted to the directory where `universal mcp --stdio` starts. New output is
staged in a sibling directory and published only to a previously nonexistent destination;
replacement and restore are separate commands that require explicit destructive flags and typed
confirmations. MCP conversion jobs are disabled unless `--allow-new-output` is supplied and are
confined to new destinations under the startup root. UNIVERSAL never modifies the source project
and never executes target project scripts; optional compile checks are fixed commands behind
`--allow-execution` plus a typed confirmation.

The dependency allowlist is configured in `deny.toml`, and CI is configured to run `cargo-deny`
and `cargo-audit` (CI has not yet started a job). `universal sbom` emits a CycloneDX inventory
from the embedded lockfile; each native release artifact is configured to be accompanied by the
inventory and a checksum. The SBOM describes the locked workspace graph, not a platform-specific
binary dependency set. Signed release provenance is not yet published; tagged releases are
configured to generate GitHub artifact attestations. See [docs/LICENSES.md](docs/LICENSES.md).
