# Supported Matrix

| Capability | Status | Notes |
|---|---|---|
| Extension-based language hints | Implemented | C/C++, C#, Go, Java/Kotlin, JavaScript/TypeScript, Python, Rust, Swift. This is not parsing. |
| TypeScript/TSX syntax parsing | Implemented as syntax-only | Tree-sitter reports CST root/error facts and source spans only; no symbols, types, or conversion. |
| TypeScript interface → Pydantic/FastAPI DTO | Partial vertical slice | Exported interfaces with string, number, boolean, primitive arrays, optional/union-null properties, and resolved same-file references to other exported interfaces convert to Pydantic models; unresolved, cross-file, or unsupported constructs block. |
| TypeScript interface → Rust struct | Partial second target | The same exported-interface subset maps to standalone Rust structs; unresolved/cross-file references and by-value recursive type cycles block, while array-indirected recursion is supported; generated output is not compiled automatically. |
| Coordinated DTO multi-target conversion | Partial | One DTO extraction can generate the Pydantic backend and Rust shared-target output together, with one staged publish and combined report; bounded in-process extraction/backend-generation reuse is available, while per-file parsing and output-file reuse are not. |
| Manifest-level project discovery | Partial | Cargo, `package.json`, `pyproject.toml`, `requirements.txt`; Cargo direct/workspace/target, Python project/Poetry/requirements, and JavaScript dependency inventory; JavaScript dependency evidence for React, Next.js, Vue, Nuxt, Svelte, SvelteKit, Angular, Astro, Express, Fastify, and NestJS; npm/Yarn/pnpm/Bun declarations and npm/Yarn/pnpm lockfiles. Declared Cargo, npm/Yarn, and pnpm workspace members resolve supported `*`/`?`/`**` patterns and exclusions; pnpm `packages` supports block and one-line flow scalar lists. Unsupported YAML shapes and advanced glob syntax fail explicitly. Local Cargo/Poetry paths and resolvable JavaScript `workspace:`, `file:`, `link:`, and `portal:` dependencies are reported as edges; PEP 621 path references are detected only as `file:` direct references. Malformed supported manifests fail explicitly. |
| React + TypeScript project scaffold | Implemented | Emits a small deterministic source/config scaffold; build not run. |
| Python + FastAPI project scaffold | Implemented | Emits a small deterministic source/config scaffold; dependencies are not installed. |
| General semantic source parsing / conversion | Not implemented | One bounded DTO conversion pair is supported; arbitrary source-to-target translation is not. |
| Structured semantic IR foundation | Partial | Versioned typed nodes cover modules, declarations, types, expressions, statements, features, and source spans with JSON serialization and structural validation. The bounded TypeScript DTO frontend emits typed struct IR with source spans, and the Pydantic/Rust DTO backends consume it; general source-language analysis remains unavailable. |
| Versioned planning IR | Partial | Stable plan IDs and target nodes exist for scaffolds and the narrow DTO path. Supported DTO plans include semantic IR; unsupported syntax/types are reported as explicit gaps. General source planning remains unavailable. |
| Replacement, in-place writes, backup/restore | Partial | Scaffold replacement is explicit and retains sibling backups; source replacement, atomic journal recovery, and Git worktrees remain unavailable. |
| Toolchain installation / project scripts | Not implemented | No installs or project scripts are run. |
| Operation reports/provenance | Implemented for scaffold and DTO operations | Manifest, diagnostics, provenance, and Markdown report are emitted; arbitrary source semantic provenance remains unavailable. |
| Locked dependency SBOM | Implemented | `universal sbom` emits CycloneDX 1.5 inventory for the locked workspace dependency graph with registry package checksums; it can include target-specific crates and is not a per-platform binary SBOM. License acceptability is verified separately by `cargo-deny`. |
| Plugin manifest registry | Partial | Lists scaffold generators and both bounded DTO backends; dynamic plugin loading remains unavailable. |
| MCP | Partial | Analysis/spec/plan/inspection/report tools, static catalogs/prompts, workspace-scoped persisted jobs and results, restart recovery, cross-process cancellation, retry, and backup restoration gated by expiring one-time local interactive approval are implemented. Official SDK elicitation/tasks, external-client acceptance, toolchain installation, and destructive in-place/Git worktree operations remain unavailable. |

“Generated” means files were emitted and published to a new directory. It does not mean built,
tested, or validated.
