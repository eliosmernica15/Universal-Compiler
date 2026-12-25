# CLI Reference

All commands run locally. JSON output uses schema version 1 where a schema version is included.

| Command | Current behavior |
|---|---|
| `universal` | Terminal analysis, conversion and scaffold wizard with multi-select targets; also offers a read-only plan preview, a history/plugins/toolchains view and output validation. |
| `init [path] [--editor]` | Create `universal.project.toml` in an existing directory; never overwrite. `--editor` opens an exact executable from `EDITOR` (or a platform fallback) and validates the edited file. |
| `analyze [path] [--json]` | Scan manifests, selected source extensions, frameworks, dependencies, ignored directories, resolvable declared workspace members, and local Cargo/JavaScript dependency edges. pnpm `packages` lists support block and one-line flow scalar forms. |
| `projects [path] [--json]` | List manifest-backed project candidates, resolved Cargo/npm/Yarn/pnpm workspace members, and local Cargo/JavaScript dependency edges found under a directory. |
| `inventory [path] [--json]` | Multi-language source inventory: components, language groups, per-file classification, dependencies, contracts and a deterministic fingerprint. Mixed-language projects are inventoried as independent groups; nothing is converted by this command. |
| `parse [path] [--json]` | Syntax-only TypeScript/TSX Tree-sitter report. It does not perform semantic analysis or conversion. |
| `languages` | List semantic frontends (TypeScript, Python, JavaScript JSDoc, Go; all partial) and recognizable file extensions, explicitly separating identification from semantic support. |
| `targets` | List current scaffold targets, module conversion targets (Python dataclasses, Rust module, Go module) and the partial structural conversion pairs. |
| `frameworks` | List only current scaffold framework combinations. |
| `plugins` / `plugins info <plugin-id>` | List built-in plugin manifests plus installed dynamic plugins, or retrieve one plugin record. |
| `plugins install <bundle> [--allow-destructive --confirm …]` | Validate and atomically install a process-isolated plugin bundle; replacement requires `UNIVERSAL-PLUGIN-REPLACE-CONFIRMED`. |
| `plugins remove <plugin-id> --allow-destructive --confirm UNIVERSAL-PLUGIN-REMOVE-CONFIRMED` | Remove an installed dynamic plugin. |
| `plugins rollback <plugin-id> --allow-destructive --confirm UNIVERSAL-PLUGIN-ROLLBACK-CONFIRMED` | Restore the newest retained bundle of an installed dynamic plugin (a second rollback returns to the bundle you rolled back from). |
| `plugins conformance <plugin-id>` | Run an installed plugin's declared conformance suite in its isolated subprocess. |
| `compare <path-a> <path-b> [--json]` | Compare manifest, language, framework, dependency, and file-level changes; reports exact counts and at most 100 sample paths per change category, excluding ignored build outputs. |
| `compatibility <source> <target>` | Reports the documented partial pairs (TypeScript DTOs and TypeScript/Python/JavaScript/Go/Java module conversions) and marks other pairs unsupported. |
| `compatibility --inventory <path> --targets <python,rust,go> [--sources all\|typescript,python,...] [--json]` | Compute the N x M compatibility matrix over the selected source language groups and target outputs, with a fail-closed preflight decision. Exits 3 when any selected pair lacks behavior acceptance evidence. |
| `spec validate <file> [--json]` | Validate schema version 1 TOML and supported fields. |
| `plan [path] --spec <file> [--output <new-path>] [--dependency-plugin <id>] [--json]` | Read-only planning for supported scaffolds and the partial DTO/module pairs. An installed dependency-mapper plugin can contribute validated dependency mappings and diagnostics to the plan. |
| `preview [path] --spec <file> [--output <path>] [--dependency-plugin <id>] [--json]` | Read-only plan preview: compatibility, operations, diagnostics, dependency mappings, unsupported features and IR node count. It never writes output and reports (instead of failing on) an existing destination. |
| `watch [path] --spec <file> [--once] [--json]` | Poll the project fingerprint and emit a fresh plan whenever the source changes; `--once` performs a single cycle. Conversion remains a separate confirmed command. |
| `convert [path] --target <python\|rust\|go> [--target ...] [--source all-supported\|<languages>] [--output <new-path>] [--json]` | Fan-out shorthand without a spec file: one analysis generates every selected target project atomically. Repeatable and comma-separated. Cannot be combined with `--spec` or plugin options. |
| `convert [path] --spec <file> [--output <path>] [--source-language <typescript\|javascript\|python\|go\|java>] [--frontend-plugin <id>] [--dependency-plugin <id>] [--validator-plugin <id>] [--json]` | Generate a supported scaffold or convert TypeScript/Python/JavaScript/Go/Java sources. `--source-language` selects one built-in semantic frontend for a module conversion (useful for a mixed-language project; only files of that language are parsed, and it cannot be combined with `--frontend-plugin` or an external module backend). DTO specs emit Pydantic models or standalone Rust structs; module specs (`python` + `dataclasses`, `rust` + `module`, `go` + `module`) emit Python dataclasses, a Rust module or a Go package for interfaces, aliases, enums, and typed functions. A schema version 1 conversion spec may select a backend target and an optional shared target; a schema version 2 spec declares any positive number of `[[outputs]]` entries (resource-capped, not a two-target limit). All outputs publish together atomically. Mixed-language projects are converted per language group into confined subprojects under each target directory; component boundaries are preserved and cross-language calls are not merged. Installed process-isolated frontend, dependency-mapper and validator plugins participate in module conversion; resolver mappings and validator findings appear in the result, manifest, provenance, diagnostics and report. A blocking validator finding prevents publication. Module conversion reuses unchanged generated files per target and reports per-target (`output_cache_status`) and per-file (`output_cache_files`) hit/miss decisions; a changed module invalidates itself and every dependent file. Destination must not exist. |
| `validate <output-path> [--json]` | Inspect an output: frontend, Python/Rust/Go backend presence and required toolchains. Build and test statuses remain `not-run`. |
| `validate <output-path> --run --allow-execution --confirm UNIVERSAL-VALIDATE-CONFIRMED` | Run fixed local TypeScript, Python syntax, standalone Rust compile or Go build checks only after explicit confirmation; no shell or installs. Application test status remains `not-run`. |
| `replace <output-path> --spec <file> --allow-destructive --confirm UNIVERSAL-REPLACE-CONFIRMED` | Replace an existing output with a staged scaffold and retain a sibling backup. |
| `backups [directory]` | List UNIVERSAL sibling backup directories. |
| `recover [directory] [--run --confirm UNIVERSAL-RECOVER-CONFIRMED] [--json]` | Inspect interrupted journaled transactions, or roll them back/complete them after the exact confirmation. |
| `approve <challenge-id> [--json]` | Confirm a pending restore request in a local interactive terminal. Displays the bound action and target, requires typing the displayed phrase, and rejects piped/non-interactive confirmation. |
| `jobs list|status|result|cancel` | Retrieve, cancel or read the final result of persisted MCP jobs for the current canonical workspace. Records are stored under the current user's state directory; conversion TOML is not persisted. `jobs retry` is intentionally absent: retry needs the originating MCP server session because the raw spec is kept only in its memory. |
| `history [directory]` | List persisted scaffold/conversion manifests under a bounded scan (100,000 directory entries, 64 levels, 10,000 manifests, 32 MiB total manifest data); ignores build/dependency/cache directories. |
| `report [path] [--json]` | Read the four bounded report artifacts from one generated output directory and enforce the startup/output path boundary. |
| `restore <backup-path> --destination <path> --allow-destructive --confirm UNIVERSAL-RESTORE-CONFIRMED` | Restore a retained backup. |
| `doctor [--json]` | Probe local Rust, C/C++, Swift/Xcode, Java/Kotlin, .NET, Python, JavaScript/TypeScript, Go, and Dart commands; prints grouped human-readable output by default and schema-versioned JSON with `--json`. Distinguishes detected, missing, and failed probes without installing anything. Flutter version probing is skipped to avoid implicit SDK bootstrap. |
| `toolchains list` / `toolchains doctor` | Same human-readable local toolchain inventory as `doctor`. |
| `toolchains install <toolchain-id>` | Fail closed; reports that installation is unavailable and never executes an installer. |
| `cache stats` / `cache inspect [--json]` | Report the persistent plan, module-output and per-file module caches plus this process's in-memory module IR/output/file caches, or list plan-cache, module-output and per-file entries with size and modification time. |
| `cache clear --confirm UNIVERSAL-CACHE-CLEAR-CONFIRMED [--json]` | Remove the shared persistent cache directory (plan cache, module-output disk cache and per-file module cache) after the exact confirmation. |
| `mcp --stdio` | Start read-only MCP tools on stdio; new-output conversion is disabled. |
| `mcp --stdio --allow-new-output` | Explicitly enable bounded, startup-root-confined DTO and module conversion jobs; module jobs can dispatch installed frontend, backend, dependency-resolver and validator plugins through explicit tool arguments. Replacement, restore, installs, and command execution remain unavailable. |
| `mcp --doctor [--json]` | Launch an isolated local stdio server and verify protocol negotiation, capability advertisement, and tool/resource/resource-template/prompt discovery. |
| `sbom` | Emit a CycloneDX 1.5 SBOM for the embedded locked workspace dependency graph (including target-specific locked crates); registry archive SHA-256 values are included, while `cargo-deny` remains the license audit source. |
| `version` / `license-report` | Print version/schema and current license-policy status. |

Exit codes currently distinguish invalid arguments (2), unsupported operation (3), failed
preflight (4), missing validation toolchain (5), validation failure (6), output conflict (7), and
internal error (10). `preview` follows the planning codes (2/3/4) and never writes output.
`jobs result` exits 6 when the persisted job did not succeed, while still printing the
structured result or terminal error. Options are validated per command: a flag that belongs to
another command (for example `--frontend-plugin` on `plan` or `--allow-destructive` on
`analyze`) is rejected instead of being silently ignored.
