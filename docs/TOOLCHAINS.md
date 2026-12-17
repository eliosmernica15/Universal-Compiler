# Toolchains

UNIVERSAL does not install toolchains or project dependencies. `doctor`, `toolchains list`,
and `toolchains doctor` report versions found on `PATH` for Rust, Node.js, and Python. A
missing executable is reported as unavailable; these commands do not change the environment.

The confirmed `validate` execution path is intentionally limited:

| Generated output | Fixed command | Requirement |
|---|---|---|
| Frontend scaffold | `tsc --noEmit -p tsconfig.json` | Local `tsc` on `PATH`. |
| Python backend scaffold or DTO output | `python -m compileall -q backend` | Local `python` on `PATH`. |
| Standalone Rust DTO output | `rustc --edition=2021 --crate-type=lib --emit=metadata --crate-name=universal_validation --out-dir <temporary-directory> models.rs` | Local `rustc` on `PATH`; compiler output is written to a unique temporary directory and removed. |

Validation requires both `--run` and `--allow-execution`, plus the exact confirmation
`UNIVERSAL-VALIDATE-CONFIRMED`. It invokes fixed executables with fixed arguments and a
generated output directory as the working directory. It does not use a shell, invoke package
scripts, install packages, run tests, or execute arbitrary project commands. Results distinguish
compiler status from test status. `test_status` remains `not-run`; compile checks are not a
substitute for application tests.

The full toolchain manager, dependency installation approval flow, arbitrary test configuration,
and cross-platform verification matrix remain planned.
