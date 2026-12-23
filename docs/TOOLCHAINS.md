# Toolchains

UNIVERSAL never installs toolchains or project dependencies. It detects what is
already on the machine, fingerprints the executables it finds, and runs only a
fixed set of compile checks after explicit confirmation. This document describes
exactly what is reported, what is executed, and what remains unavailable.

## Detection

`universal doctor [--json]`, `universal toolchains list` and
`universal toolchains doctor` probe the supported local commands and report one
entry per command. `doctor --json` is the structured form; the MCP resource
`universal://toolchains` exposes the same report.

Each command entry can contain:

| Field | Meaning |
|---|---|
| `status` | `detected`, `not-detected`, `probe-failed`, `version-unavailable`, `platform-unavailable` or `not-probed`. |
| `classification` | Normalized explanation: `installed`, `not-installed`, `probe-error`, `installed-version-unknown`, `platform-unavailable` or `not-probed`. This is the explicit probe-error versus not-installed distinction. |
| `version` | The bounded version string printed by the tool, or `null`. |
| `executable_identity` | Resolved canonical executable path, size, and a SHA-256 fingerprint of its contents when readable and at most 256 MiB. `publisher_signature` is always `not-verified`. |
| `binary` | Format (`pe`, `elf`, `macho`, `script`, `unknown`), architecture read from the real file header, and host platform compatibility (`native`, `emulated-or-incompatible`, `incompatible`, `interpreter`, `unknown`). |
| `provenance` | Best-effort source inference from the executable path (rustup, cargo-bin, nvm, fnm, volta, scoop, chocolatey, winget, pyenv, conda, Homebrew, official Node installer, Go, JDK, Xcode, Python). It is always labeled `inferred-from-executable-path`; publisher identity is not verified. |
| `runtime_sdk` | Runtime or SDK association where it can be determined without guessing: the Node runtime for npm, the interpreter itself for Python, `GOROOT`, `JAVA_HOME`/`GRADLE_HOME`/`KOTLIN_HOME`, `DOTNET_ROOT`, `DEVELOPER_DIR`/`SDKROOT`, `FLUTTER_ROOT`, or `RUSTUP_HOME`/`CARGO_HOME`. `null` when unknown. |
| `capabilities` | Static description of what the tool can do (for example `compile-rust`, `typecheck-typescript-frontend`, `ast-syntax-check-python`, `build-go-backend`). Capabilities are not permissions: UNIVERSAL invokes only the fixed commands in the execution table below. |
| `diagnostic` / `reason` | Bounded explanation for a failed probe, an unavailable version, or an intentionally skipped probe. |
| `tool_entry_point` | For Windows npm, the adjacent `npm-cli.js` entry point and its own fingerprint, because npm is executed through Node rather than through a `.cmd` shim. |

The report also records the host platform (`os`, `architecture`, `family`,
executable suffix), the fingerprint policy, and the installation status.

### Fingerprints are not signatures

The SHA-256 value identifies a file's contents. It does not prove who built or
published it, and UNIVERSAL does not treat it as publisher signature
verification. No signature-verification claim is made anywhere in the report.
On Windows, npm is resolved through the Node executable and its JavaScript entry
point rather than launching a `.cmd` shim through a shell. `xcodebuild` is
reported as `platform-unavailable` outside macOS and is never invoked there.
Flutter is deliberately `not-probed` because a first invocation may bootstrap SDK
files. Detection does not modify the environment.

### Bounded probing

Probes run with at most four in flight, are collected into a sorted map (so the
report order never depends on timing), and each probe has a 30-second time limit
and a 256 KiB output limit. A probe that exceeds its time limit is terminated and
reported as `probe-failed`; output beyond 256 KiB is truncated.

## Installation

Installation is **UNAVAILABLE**. `universal toolchains install <toolchain-id>`
exits with code 3 and runs no installer. With `--json` it prints a structured
refusal.

Reason: this environment has no network or package-registry access, and no
pinned official release metadata with checksums or publisher signatures is
configured or verified. Writing a custom downloader without verification would
not be supply-chain safe, so it is not done.

A trustworthy installer would need, at minimum:

- official source metadata with pinned versions;
- download checksum and publisher signature verification;
- archive path-traversal defense and safe extraction;
- atomic install with rollback and version coexistence;
- explicit per-toolchain confirmation;
- user-local installation by default, with `PATH` changes only on consent;
- no arbitrary shell script execution;
- an audit log with provenance.

**Owner action:** provide pinned official release metadata plus checksums or
signatures for each toolchain (or approve a trusted package-manager
integration), then approve the installer design before implementation.

## Build/test execution policy

`universal validate <output> --run --allow-execution --confirm
UNIVERSAL-VALIDATE-CONFIRMED` is the only product path that executes toolchain
commands (installed dynamic plugins are separate, explicitly installed executables).
Both flags and the exact confirmation are required; the report records the consent
alongside what ran.

| Generated output | Fixed command | Working directory |
|---|---|---|
| Frontend scaffold | `tsc --noEmit -p tsconfig.json` | `frontend/` |
| Rust DTO output (`backend/models.rs` or `shared/models.rs`) | `rustc --edition=2021 --crate-type=lib --emit=metadata --crate-name=universal_validation --error-format=json --out-dir <temporary-directory> models.rs` | the model's directory |
| Python backend scaffold or DTO output | `python -I -B -c <fixed AST syntax check> backend` | the output root |
| Go backend | `go build ./...` | `backend/` |

The fixed Python program parses every generated `.py` file with `ast.parse`; it
does not import or execute it and writes no bytecode.

Every invocation follows the same policy:

- **Exact executable path.** The program is resolved through `PATH` first and
  the resolved path is recorded. An unresolvable program is reported as
  `toolchain-missing`, never silently skipped.
- **Structured argument vector.** Arguments are passed as a vector; no shell,
  no interpolation, no package scripts.
- **Controlled working directory**, recorded per command.
- **Allowlisted environment.** The child environment is cleared and rebuilt
  from: `SYSTEMROOT`/`WINDIR`, `HOME`/`USERPROFILE`, toolchain variables
  (`RUSTUP_HOME`, `CARGO_HOME`, `JAVA_HOME`, `GOROOT`, `DOTNET_ROOT`, `SDKROOT`,
  `DEVELOPER_DIR`, `FLUTTER_ROOT`), a per-invocation `TEMP`/`TMP`, a minimal
  `PATH` (the executable's directory plus system directories) and a UTF-8
  locale. `NODE_OPTIONS`, `PYTHONPATH`, `RUSTFLAGS`, `RUSTC_WRAPPER` and every
  other inherited variable are dropped. Go additionally gets
  `GOTOOLCHAIN=local`, `GOPROXY=off` and private `GOCACHE`/`GOPATH` directories
  so it can never fetch a toolchain or module.
- **Timeout and cancellation.** Each command has a 300-second wall-clock limit.
  On timeout the process tree is terminated: on Windows the fixed system
  utility `taskkill /PID <pid> /T /F` is invoked with a structured argument
  vector (no shell), then the child is killed; on Unix, non-interactive runs put
  the child in its own process group and the group receives `SIGKILL`, while
  interactive runs stay in the terminal's foreground group so Ctrl-C reaches
  the child (the direct child is then killed on timeout).
- **Output limits.** stdout and stderr are each drained continuously and kept
  up to 256 KiB; truncation is flagged. Draining continues after the limit so a
  full pipe can never deadlock the child.
- **Resource limits.** Wall-clock time and output size are enforced. CPU and
  memory quotas are not enforced, because that requires OS-specific job-object
  or cgroup integration that is not implemented.
- **Structured diagnostics.** `rustc` runs with `--error-format=json` and its
  diagnostics (including cargo's `compiler-message` wrapper shape) are parsed
  into level, code, message and bounded spans. TypeScript, Python AST and Go
  text diagnostics are parsed where they have a structured shape. The bounded
  raw output is retained too.
- **Record of what ran.** Each command record contains the name, argument
  vector, resolved executable, working directory, exit code, success,
  `timed_out`, duration, bounded stdout/stderr, truncation flags and parsed
  diagnostics.

`test_status` remains `not-run`: compile checks are not application tests, and
project scripts, test suites and package installation are never executed.

## Remaining planned work

- A trustworthy toolchain installer (see owner action above).
- Dependency installation and an approval flow.
- Arbitrary project test configuration and execution.
- CPU/memory quotas for executed processes.
- Build validation for a generated Rust module crate and for Go output published under
  the shared role (`validate --run` selects Rust DTO `models.rs` files and `backend/go.mod` only).
- Cross-platform verification of the execution policy (the Unix process-group
  path is compiled but not exercised on Windows).
