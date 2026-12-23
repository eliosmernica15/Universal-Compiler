# Rust-only implementation policy

## Policy

All first-party UNIVERSAL application code (CLI, MCP server, compiler pipeline,
frontends, backends, plugin host, transactions, tests) is Rust, in the one Cargo
workspace described in `docs/architecture/decisions/0001-single-rust-workspace.md`.
No first-party Python, Node/JavaScript, C/C++, Go or shell helper application is part of
the product, its build or its test harness. Test fixtures written in TypeScript,
Python, JavaScript and Go are input data for the converter, not product code.

Dependencies that contain native non-Rust code are allowed only when recorded and
audited here. Replacing a parser requires a separate decision record evaluating
pure-Rust alternatives.

## First-party source inventory (this snapshot, Windows)

- 58 `.rs` files across `apps/` and `crates/`.
- Non-Rust files in the workspace: configuration (`.toml`, `.json`, `.yml`,
  `.gitignore`, `rust-toolchain.toml`), documentation (`.md`), the MIT `LICENSE`, and
  test fixtures (TypeScript, Python, JavaScript, Go, `.fixture`, `.env.local`, `.svg`).
- No first-party `.sh`, `.ps1`, `.bat`, `.c`, `.cpp` or product `.go`/`.js`/`.py` files.
- The only child processes the product spawns are the installed dynamic plugin
  executable (by design), the fixed validation and toolchain probe commands listed in
  `docs/TOOLCHAINS.md`, `taskkill` for Windows process-tree termination, and the editor
  the user chose for `init --editor`.

## Native / FFI dependency list

| Dependency | What is native | Why it is present | Audit note |
|---|---|---|---|
| `tree-sitter` 0.27 (C runtime) | C parser runtime compiled by `cc` | Parsing for the TypeScript/TSX, Python and Go frontends | Third-party, MIT. Not first-party code. |
| `tree-sitter-typescript` 0.23 | C grammar (TypeScript and TSX) | TypeScript syntax frontend | Third-party, MIT. |
| `tree-sitter-python` 0.25 | C grammar | Python semantic frontend | Third-party, MIT. |
| `tree-sitter-go` 0.25 | C grammar | Go semantic frontend | Third-party, MIT. |
| `rmcp` 3.15 | Pure Rust SDK; no native code | MCP service and stdio transport | Pinned with `unicode-ident` 1.0.0 and `unicode-normalization` 0.1.24 for license policy (ADR 0003). |

The `cc` crate runs only at build time to compile the grammars. `cargo deny` and
`cargo audit` cover this dependency graph. JavaScript (JSDoc) source is normalized to
TypeScript text and parsed by the TypeScript grammar; it adds no native dependency.

## `unsafe` inventory

The workspace lint sets `unsafe_code = "deny"` for every first-party crate, so new
`unsafe` fails the build. Every exception carries `#[allow(unsafe_code)]` with a
comment and lives in `apps/universal-cli/src/main.rs`:

| Function | Platform | Justification | Hazard review |
|---|---|---|---|
| `terminate_process_group` | Unix (`cfg(unix)`) | The child is spawned as its own process group (`CommandExt::process_group`), so `kill(-pid, SIGKILL)` terminates the whole tree after a timeout. | PID is rejected when `0` or above `i32::MAX`; the negated PID can only target the group just created. Signal 9 sends no data. |
| `process_is_alive` | Unix (`cfg(unix)`) | `kill(pid, 0)` performs the standard existence/permission check without delivering a signal. | PID range-checked; `EPERM` is treated as alive. PID reuse can report a recycled process as alive; this only affects liveness hints. |
| `process_is_alive` | Windows (`cfg(windows)`) | `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)` + `GetExitCodeProcess` + `CloseHandle` checks a persisted job's process without terminating it. | Null handle is handled; `GetExitCodeProcess` result is checked; `CloseHandle` is called exactly once on every non-null path. Same PID-reuse caveat. |
| `replace_private_file` | Windows (`cfg(windows)`) | Atomic replacement of private state files (approval/job records) needs `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH`, because `rename` does not replace an existing file on Windows. | Source and destination are NUL-terminated UTF-16 buffers owned by `Vec`s that outlive the call; the return value is checked with `last_os_error`. Destinations are validated private state paths. |

These four functions were reviewed by reading the code; no independent reviewer has
audited them. `docs/THREAT-MODEL.md` records the same review and residuals.

## Test-oracle policy

- Tests may invoke installed target toolchains (`node`, `python`, `go`, `rustc`,
  `cargo`, `tsc`) **only** to validate or execute generated code and to run the
  original source as an oracle. They never install anything, never run package
  managers for the product, and never use a project's own scripts.
- Tests that need a missing runtime skip with a printed notice (for example
  `node not installed; skipping oracle comparison`). A skipped test is not evidence.
- The product never runs these commands implicitly: `validate --run` requires
  `--allow-execution` plus the exact typed confirmation, and only runs the fixed
  commands in `docs/TOOLCHAINS.md`.
- Fixtures are original, checked in, and small; no network is required.
