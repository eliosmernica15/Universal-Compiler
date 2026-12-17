# Interactive Workflow

Running `universal` with no command scans the current working directory for manifest-backed
project candidates. If nested candidates exist, the terminal lets the user choose a root or keep
the current directory. If no manifest is found, it accepts a typed local path (or the current
directory, which is useful when creating a scaffold). Paths with spaces can be entered normally;
quoted paths are also accepted.

The wizard then offers:

1. Analyze only (the default).
2. Convert the project.
3. Create a project using a supported scaffold.
4. Analyze a different existing directory.

## Convert

The conversion workflow walks the complete supported path:

1. Detected source components are listed with their conversion status.
2. One or more source components can be selected by number. Components without a backend
   produce an explicit compatibility warning; the user may continue with the convertible ones.
3. Compatible target languages are listed (Python + Pydantic DTOs, Rust struct DTOs, Python +
   dataclasses module, Rust module). Multiple targets can be selected; incompatible
   combinations are refused with a warning instead of being silently dropped.
4. Dependency mappings for the selected target ecosystems are printed with their explicit
   equivalence class (direct, adapter, manual, unsupported) and a note.
5. A deterministic conversion plan is generated and previewed with its compatibility,
   operations, unsupported features, and diagnostics.
6. The output directory is confirmed, and the conversion runs only after explicit
   confirmation.
7. The generated output is inspected (frontend/backend presence, Rust model count) and the
   report and manifest paths are printed. Build and test status remain `not-run` until the
   separate confirmed validation command is run.

Nothing is installed or executed by the wizard, and it never replaces an existing directory.

## Scaffold

The scaffold choice offers React + TypeScript frontend only, Python + FastAPI backend only, or
both. The wizard asks for a project name, shows the default new output directory, and asks before
generating beside the selected root.

For scripted use, the same operations are available noninteractively through `plan`, `convert`,
`validate`, and `recover`; see [`CLI.md`](CLI.md).
