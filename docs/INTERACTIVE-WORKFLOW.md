# Interactive Workflow

Running `universal` with no command scans the current working directory for manifest-backed
project candidates. If nested candidates exist, the terminal lets the user choose a root or keep
the current directory. If no manifest is found, it accepts a typed local path (or the current
directory, which is useful when creating a scaffold). Paths with spaces can be entered normally;
quoted paths are also accepted.

The wizard then presents:

1. Analyze only (the default).
2. Create a project using a supported scaffold.
3. Analyze a different existing directory.

The scaffold choice then offers React + TypeScript frontend only, Python + FastAPI backend
only, or both. The wizard asks for a project name, shows the default new output directory, and
asks before generating beside the selected root. It does not replace an existing directory,
install dependencies, or run project scripts.

For partial TypeScript-interface-to-Pydantic DTO or Rust-struct conversion, use a versioned
TOML spec with `project.mode = "convert"` and the supported backend target. To generate both
targets in one operation, add Rust as the `shared` role; see
[`PROJECT-SPEC.md`](PROJECT-SPEC.md). The wizard does not yet expose the full target-dimension
selection, project graph selection, multi-target profiles, or conversion workflow from the
master plan.
