# CLI Reference

All commands run locally. JSON output uses schema version 1 where a schema version is included.

| Command | Current behavior |
|---|---|
| `universal` | Terminal analysis/scaffold wizard with frontend-only, backend-only, or combined target selection. |
| `init [path] [--editor]` | Create `universal.project.toml` in an existing directory; never overwrite. `--editor` opens an exact executable from `EDITOR` (or a platform fallback) and validates the edited file. |
| `analyze [path] [--json]` | Scan manifests, selected source extensions, frameworks, dependencies, ignored directories, resolvable declared workspace members, and local Cargo/JavaScript dependency edges. pnpm `packages` lists support block and one-line flow scalar forms. |
| `projects [path] [--json]` | List manifest-backed project candidates, resolved Cargo/npm/Yarn/pnpm workspace members, and local Cargo/JavaScript dependency edges found under a directory. |
| `parse [path] [--json]` | Syntax-only TypeScript/TSX Tree-sitter report. It does not perform semantic analysis or conversion. |
| `languages` | List recognizable file extensions and explicitly report that no semantic frontend is implemented. |
| `targets` | List current scaffold targets and the two partial TypeScript DTO target pairs. |
| `frameworks` | List only current scaffold framework combinations. |
| `plugins` / `plugins info <plugin-id>` | List built-in plugin manifests plus installed dynamic plugins, or retrieve one plugin record. |
| `plugins install <bundle> [--allow-destructive --confirm …]` | Validate and atomically install a process-isolated plugin bundle; replacement requires `UNIVERSAL-PLUGIN-REPLACE-CONFIRMED`. |
| `plugins remove <plugin-id> --allow-destructive --confirm UNIVERSAL-PLUGIN-REMOVE-CONFIRMED` | Remove an installed dynamic plugin. |
| `plugins conformance <plugin-id>` | Run an installed plugin's declared conformance suite in its isolated subprocess. |
| `compare <path-a> <path-b> [--json]` | Compare manifest, language, framework, dependency, and file-level changes; reports exact counts and at most 100 sample paths per change category, excluding ignored build outputs. |
| `compatibility <source> <target>` | Reports the four partial TypeScript pairs (Pydantic DTO, Rust DTO, Python dataclasses module, Rust module) and marks other pairs unsupported. |
| `spec validate <file> [--json]` | Validate schema version 1 TOML and supported fields. |
| `plan [path] --spec <file> [--output <new-path>] [--dependency-plugin <id>] [--json]` | Read-only planning for supported scaffolds and the partial TypeScript DTO/module pairs. An installed dependency-mapper plugin can contribute validated dependency mappings and diagnostics to the plan. |
| `watch [path] --spec <file> [--once] [--json]` | Poll the project fingerprint and emit a fresh plan whenever the source changes; `--once` performs a single cycle. Conversion remains a separate confirmed command. |
| `convert [path] --spec <file> [--output <path>] [--frontend-plugin <id>] [--dependency-plugin <id>] [--validator-plugin <id>] [--json]` | Generate a supported scaffold or convert TypeScript/Python sources. DTO specs emit Pydantic models or standalone Rust structs; module specs (`python` + `dataclasses`, `rust` + `module`) emit Python dataclasses or a Rust module for interfaces, aliases, enums, and typed functions. A conversion spec may select a backend target and an optional shared target; all outputs publish together. Installed process-isolated frontend, dependency-mapper and validator plugins participate in module conversion; resolver mappings and validator findings appear in the result, manifest, provenance, diagnostics and report. A blocking validator finding prevents publication. Destination must not exist. |
| `validate <output-path> [--json]` | Confirm the output exists. Build and test statuses remain `not-run`. |
| `validate <output-path> --run --allow-execution --confirm UNIVERSAL-VALIDATE-CONFIRMED` | Run fixed local TypeScript, Python syntax, or standalone Rust compile checks only after explicit confirmation; no shell or installs. Application test status remains `not-run`. |
| `replace <output-path> --spec <file> --allow-destructive --confirm UNIVERSAL-REPLACE-CONFIRMED` | Replace an existing output with a staged scaffold and retain a sibling backup. |
| `backups [directory]` | List UNIVERSAL sibling backup directories. |
| `recover [directory] [--run --confirm UNIVERSAL-RECOVER-CONFIRMED] [--json]` | Inspect interrupted journaled transactions, or roll them back/complete them after the exact confirmation. |
| `approve <challenge-id> [--json]` | Confirm a pending restore request in a local interactive terminal. Displays the bound action and target, requires typing the displayed phrase, and rejects piped/non-interactive confirmation. |
| `jobs list|status|cancel` | Retrieve or cancel persisted MCP jobs for the current canonical workspace. Records are stored under the current user's state directory; conversion TOML is not persisted. |
| `history [directory]` | List persisted scaffold/conversion manifests under a bounded scan (100,000 directory entries, 64 levels, 10,000 manifests, 32 MiB total manifest data); ignores build/dependency/cache directories. |
| `report [path] [--json]` | Read the four bounded report artifacts from one generated output directory and enforce the startup/output path boundary. |
| `restore <backup-path> --destination <path> --allow-destructive --confirm UNIVERSAL-RESTORE-CONFIRMED` | Restore a retained backup. |
| `doctor [--json]` | Probe local Rust, C/C++, Swift/Xcode, Java/Kotlin, .NET, Python, JavaScript/TypeScript, and Dart commands; prints grouped human-readable output by default and schema-versioned JSON with `--json`. Distinguishes detected, missing, and failed probes without installing anything. Flutter version probing is skipped to avoid implicit SDK bootstrap. |
| `toolchains list` / `toolchains doctor` | Same human-readable local toolchain inventory as `doctor`. |
| `toolchains install <toolchain-id>` | Fail closed; reports that installation is unavailable and never executes an installer. |
| `mcp --stdio` | Start read-only MCP tools on stdio; new-output conversion is disabled. |
| `mcp --stdio --allow-new-output` | Explicitly enable bounded, startup-root-confined DTO conversion jobs; replacement, restore, installs, and command execution remain unavailable. |
| `mcp --doctor [--json]` | Launch an isolated local stdio server and verify protocol negotiation, capability advertisement, and tool/resource/resource-template/prompt discovery. |
| `sbom` | Emit a CycloneDX 1.5 SBOM for the embedded locked workspace dependency graph (including target-specific locked crates); registry archive SHA-256 values are included, while `cargo-deny` remains the license audit source. |
| `version` / `license-report` | Print version/schema and current license-policy status. |

Exit codes currently distinguish invalid arguments (2), unsupported operation (3), failed
preflight (4), missing validation toolchain (5), validation failure (6), output conflict (7), and
internal error (10).
