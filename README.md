# UNIVERSAL

UNIVERSAL is a local, terminal-first Rust project analysis and deterministic scaffold/conversion tool.
It does not contain an AI model and does not send source code to hosted services.

> **Current status:** early implementation. Project discovery, versioned TOML spec validation,
> React + TypeScript and Python + FastAPI scaffolds, bounded TypeScript DTO conversion to
> Pydantic and Rust structs, multi-file TypeScript module conversion to Python packages and Rust
> module trees (interfaces, aliases, enums, classes, typed functions), an rmcp-based MCP stdio
> server with SEP-2663 tasks, progress, elicitation, external-client acceptance tests and
> workspace-scoped authorization, journaled transactions with recovery, and a process-isolated
> dynamic plugin runtime that can participate in conversion are implemented. Partial semantic
> frontends for TypeScript, Python, JSDoc-typed JavaScript and Go lower a typed subset into the
> shared IR, and Python, Rust and Go backends are verified by executing the original source and
> the generated program side by side. General, semantics-preserving project-wide conversion
> across all languages is not implemented. Other languages are identified from manifests and
> extensions only. GitHub Actions CI has not yet run on `main` (repository settings blocker).

## Build and run

Requires Rust stable (MSRV 1.90).

```powershell
cargo build --workspace
cargo run -- analyze .
cargo run -- --help
```

Running `universal` without arguments starts a terminal wizard. It discovers manifest-backed
project roots, lets you choose a nested project or enter a local path, and can create the
supported scaffold. It never runs project build scripts.

## Common commands

```text
universal
universal init [path]
universal analyze [path] [--json]
universal projects [path] [--json]
universal parse [path] [--json]
universal history [directory]
universal compare <path-a> <path-b> [--json]
universal languages
universal targets
universal plugins
universal plugins info <plugin-id>
universal compatibility <source> <target>
universal spec validate <file> [--json]
universal plan [path] --spec <file> [--json]
universal convert [path] --spec <file> [--output <new-path>] [--json]
universal validate <output-path> [--json]
universal doctor [--json]
universal toolchains list
universal mcp --stdio
universal mcp --stdio --allow-new-output
universal version
```

`init` creates `universal.project.toml` in an existing directory and refuses to overwrite an
existing file. `convert` creates a new sibling scaffold directory by default, or accepts a new
destination via `--output`. In addition to scaffolds, it supports a narrow TypeScript exported
interface → Pydantic DTO conversion described in [docs/PROJECT-SPEC.md](docs/PROJECT-SPEC.md).
It does not translate arbitrary business logic.

## Current scaffold targets

- Frontend: React + TypeScript for web.
- Backend: Python + FastAPI for server.
- These may be requested separately or together in the structured spec.
- TypeScript interface → Pydantic DTO and Rust struct pairs are partial; unsupported constructs block conversion.

See [installation](docs/INSTALL.md), [docs/SUPPORTED-MATRIX.md](docs/SUPPORTED-MATRIX.md),
[docs/CLI.md](docs/CLI.md), [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md),
[docs/PLUGINS.md](docs/PLUGINS.md), and [docs/MCP.md](docs/MCP.md) for precise behavior.

## Safety and license policy

Project analysis ignores common generated/dependency directories and does not follow symlinks.
MCP analysis is restricted to the directory where `universal mcp --stdio` starts. Scaffold
generation stages into a sibling directory and publishes only to a previously nonexistent
destination. MCP conversion jobs are disabled unless `--allow-new-output` is supplied and are
confined to new destinations under the startup root. It does not replace source files or execute
target project scripts.

The dependency allowlist is configured in `deny.toml`, and CI runs `cargo-deny` and
`cargo-audit`. `universal sbom` emits a CycloneDX inventory from the embedded lockfile; each
native release artifact includes the inventory and a checksum. The SBOM describes the locked
workspace graph, not a platform-specific binary dependency set. Signed release provenance is not
yet published; tagged releases are configured to generate GitHub artifact attestations. See
[docs/LICENSES.md](docs/LICENSES.md).
