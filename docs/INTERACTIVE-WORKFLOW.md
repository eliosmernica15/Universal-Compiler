# Interactive Workflow

Running `universal` with no command scans the current working directory for manifest-backed
project candidates. If nested candidates exist, the terminal lets the user choose a root or keep
the current directory. If no manifest is found, it accepts a typed local path (or the current
directory, which is useful when creating a scaffold). Paths with spaces can be entered normally;
quoted paths are also accepted.

The analysis prints languages, frameworks and build tools with their evidence and confidence,
the inventoried dependencies, and the partial semantic frontends (TypeScript, Python,
JavaScript JSDoc and Go). It then offers:

1. Analyze only (the default).
2. Convert the project.
3. Create a project using a supported scaffold.
4. Analyze a different existing directory.
5. Preview a plan from a spec file (read-only; never writes output).
6. Show project history, plugins and toolchains.
7. Validate an existing output directory (inspection, or fixed compile checks after a typed
   `UNIVERSAL-VALIDATE-CONFIRMED` confirmation).

## Convert

The conversion workflow walks the complete supported path:

1. Detected source components are listed with their conversion status: a semantic frontend
   is available for TypeScript, Python, JavaScript (JSDoc) and Go; other languages are shown
   as identified only.
2. One or more source components can be selected by number. Components without a semantic
   frontend produce an explicit compatibility warning; the user may continue with the
   supported ones.
3. Compatible target languages are listed (Python + Pydantic DTOs, Rust struct DTOs, Python
   + dataclasses module, Rust module, Go module). Multiple targets can be selected; the first
   selected module target is the backend and the second is the shared target. Incompatible
   combinations (mixing DTO and module targets) are refused with a warning instead of being
   silently dropped.
4. For module conversion the wizard asks for a source language
   (`typescript`, `javascript`, `python` or `go`), suggesting one when the selected
   components map to a single frontend; an empty answer accepts the suggestion or
   auto-detection. This is the same selection as `convert --source-language`.
5. Dependency mappings for the selected target ecosystems are printed with their explicit
   equivalence class (direct, adapter, manual, unsupported) and a note.
6. An optional dependency-resolver and output-validator plugin can be selected for module
   conversion.
7. A deterministic conversion plan is generated and previewed with its compatibility,
   operations, unsupported features, and diagnostics.
8. The output directory is confirmed, and the conversion runs only after explicit
   confirmation. An existing directory is never replaced.
9. The generated output is inspected (frontend/backend presence for Python, Rust and Go) and
   the report and manifest paths are printed. Build and test status remain `not-run` until the
   separate confirmed validation command is run.

Nothing is installed by the wizard. Only option 7 can execute commands, and only fixed local
compile checks after the typed confirmation.

## Plan preview

Option 5 asks for a spec file (and an optional output directory), creates the same
deterministic plan as `universal plan`, and prints its operations, diagnostics, dependency
mappings and unsupported features without writing anything. An existing destination is
reported, not treated as an error.

## Scaffold

The scaffold choice offers React + TypeScript frontend only, Python + FastAPI backend only, or
both. The wizard asks for a project name, shows the default new output directory, and asks before
generating beside the selected root.

For scripted use, the same operations are available noninteractively through `plan`, `preview`,
`convert`, `validate`, and `recover`; see [`CLI.md`](CLI.md).
