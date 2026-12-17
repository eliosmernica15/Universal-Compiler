# Toolchains

UNIVERSAL does not install toolchains or project dependencies. `doctor`, `toolchains list`,
and `toolchains doctor` probe the supported local compiler commands. For each probe, the JSON
report includes the resolved executable path and a SHA-256 fingerprint when the file is readable
and no larger than 256 MiB. Missing or un-fingerprintable executables are reported explicitly;
fingerprinting identifies file contents but does not verify a publisher signature or trusted
vendor identity. Human-readable output is the default; `doctor --json` returns the structured
report. On Windows, npm is probed through the adjacent `npm-cli.js` entry point using the
resolved Node executable rather than launching a `.cmd` shim through a shell; both files are
fingerprinted. `xcodebuild` is reported as platform-unavailable outside macOS and is not
invoked there. These commands do not change the environment.

The confirmed `validate` execution path is intentionally limited:

| Generated output | Fixed command | Requirement |
|---|---|---|
| Frontend scaffold | `tsc --noEmit -p tsconfig.json` | Local `tsc` on `PATH`. |
| Python backend scaffold or DTO output | `python -I -B -c <fixed AST syntax check> backend` | Local `python` on `PATH`; parses generated Python files without executing them or writing bytecode. |
| Rust DTO output (`backend/models.rs` or `shared/models.rs`) | `rustc --edition=2021 --crate-type=lib --emit=metadata --crate-name=universal_validation --out-dir <temporary-directory> models.rs` | Local `rustc` on `PATH`; each generated Rust DTO target is compiled and compiler output is written to a unique temporary directory and removed. |

Validation requires both `--run` and `--allow-execution`, plus the exact confirmation
`UNIVERSAL-VALIDATE-CONFIRMED`. It invokes fixed executables with fixed arguments and the
appropriate generated target directory as the working directory. CLI and MCP inspection recognize
generated Python DTO modules and Rust DTOs under both supported output locations. It does not use
a shell, invoke package scripts, install packages, run tests, or execute arbitrary project commands.
Results distinguish compiler status from test status. `test_status` remains `not-run`; compile
checks are not a substitute for application tests.

The full toolchain manager, dependency installation approval flow, arbitrary test configuration,
and cross-platform verification matrix remain planned.
