# MCP Server

Start the local stdio server from the project directory whose content should be visible:

```text
universal mcp --stdio
```

The server is read-only by default. To explicitly permit safe new-directory conversion jobs,
start it with:

```text
universal mcp --stdio --allow-new-output
```

This opt-in permits only supported DTO and module conversions (TypeScript DTOs, and
TypeScript, Python, JavaScript JSDoc or Go module sources) to a new
destination inside the startup root. It does not permit replacement, backup restore, dependency installation, or
arbitrary command execution. A job registry holds at most 64 recent jobs and runs at most two
conversions concurrently. Jobs expose phase/progress through polling; cancellation is accepted
only before the atomic publish phase, and staged output is discarded when cancellation is observed
at a safe boundary. Job records are retained in the current user's state directory and keyed by
the canonical MCP startup workspace. Job status, errors, and final results can be retrieved after a
server restart; interrupted active jobs are marked `recovered` and are not automatically rerun.
Raw conversion specifications are kept in process memory for retry, not persisted in job records.
On stdio disconnect, active jobs are asked to cancel before publishing and the server waits for
their safe completion before exiting.

The stdio server uses the official Rust MCP SDK (`rmcp` 3.15.0) transport and service APIs. It
answers the `initialize` handshake with protocol version `2025-11-25` (the newest revision that
still carries an `initialize` handshake) and accepts per-request metadata for
`2026-07-28` in discover/inline-lifecycle sessions. An unsupported requested version is answered
with the handshake version rather than being echoed as if supported. Requests are newline-delimited
JSON-RPC messages limited to 1 MiB. The SDK drops an oversized line and continues with subsequent
input. The legacy handshake requires `initialize` with protocol, capability, and client identity
fields, followed by `notifications/initialized`, before servicing other requests; inline-lifecycle
requests declare their protocol version in `_meta` and do not need the handshake.
Run `universal mcp --doctor` to launch a local child server and check its handshake and advertised
tool, resource, resource-template, and prompt catalogs without invoking project operations.

The SDK-backed handler uses the same application services as the CLI. Exact workspace pins for
`unicode-ident` 1.0.0 and `unicode-normalization` 0.1.24 keep the resolved SDK dependency graph
within the repository's existing license allowlist; do not remove or loosen those pins without
rechecking `cargo-deny`. The SDK provides the initialize exchange and protocol negotiation; a
small handler-side state guard also enforces that `notifications/initialized` arrives before
catalog or operation requests are serviced. The implementation supports the SEP-2663 tasks
extension for conversion jobs, progress notifications, and form elicitation. Stdout is reserved
for MCP messages; errors are written to stderr. JSON-RPC invalid requests and invalid parameters
receive protocol errors; notifications do not produce responses. Requested paths are
canonicalized and must remain inside the server's startup directory. Analysis does not follow
symlinks outside the project. The `--allow-new-output` option is an explicit local process-level
write policy; tools cannot enable it themselves.

## Tasks, progress, and elicitation

When a client declares the `io.modelcontextprotocol/tasks` extension, `universal_start_conversion`
returns a SEP-2663 task instead of an immediate summary. `tasks/get` returns live state,
`tasks/cancel` is cooperative (the job stops at the next safe boundary before publishing), and
`tasks/update` is handled by the SDK for in-task input requests (UNIVERSAL does not currently
issue any). Terminal task state is also recoverable after a server restart from the persisted
workspace-scoped job record. When a client supplies a progress token, the server emits
`notifications/progress` updates as the job moves through planning, conversion, and publishing.
If `toml` or `output` is missing from `universal_start_conversion` and the client declares form
elicitation, the server requests the conversion target and output directory through the SEP-2322
MRTR input-request flow instead of failing. MRTR results require the `2026-07-28` protocol
revision, so clients on the legacy `initialize` session (which negotiates at most `2025-11-25`)
receive an explicit error and must pass `toml`/`output` directly. Elicitation is never used to
approve destructive operations.

## Conversion job plugins

`universal_start_conversion` accepts optional module-conversion selectors in addition to
`source`/`output`/`toml`:

- `source_language`: `typescript`, `javascript`, `python`, `go`, `java` or `rust`; selects
  the built-in frontend for that language (`builtin-rust` for Rust), matching the CLI's
  `--source-language`.
- `frontend_plugin`: installed language-frontend plugin ID. Mutually exclusive with
  `source_language`.
- `backend_plugin`: installed target-backend plugin ID. Required when the spec target is
  `plugin:<id>` and must match it; rejected otherwise.
- `dependency_plugin`: installed dependency-mapper plugin ID.
- `validator_plugin`: installed validator plugin ID.

Plugin IDs are checked against the installed plugin store before a job is created. Each job
runs the plugins in its worker thread through the same application service as the CLI; a
plugin failure fails the job with `plugin_dispatch_failed`. Retrying a failed job reuses
the same selectors. DTO conversion rejects every plugin selector with `unsupported_job`.

## Version-2 multi-output jobs

`universal_start_conversion` also accepts a version-2 form instead of `toml`. Pass `source`
and `output` as usual, plus:

- `outputs`: an array of 1 to 32 objects, each `{id, language, framework?, directory}`.
  IDs must be unique; directories must be unique case-insensitively and must be safe relative
  paths (no absolute prefixes, traversal, or backslashes). Plugin backends
  (`framework: "plugin:<id>"`) are rejected for now.
- `sources` (optional): an array of canonical source language IDs
  (`typescript`, `javascript`, `python`, `go`, `java`, `rust`) restricting the conversion to
  those language groups. Omit it to convert every supported source group.

The request is validated before any job is queued; violations return `invalid_arguments`
with a specific message and create no job and no output. Version-2 jobs run through the same
multi-output conversion service as the CLI (`convert_module_for_conversion_spec`, fanout with
atomic publication), under the same workspace confinement, `--allow-new-output` gate, job
capacity, cancellation, and persisted-status rules as version-1 jobs. The job result carries
`conversion: "v2-multi-output"`, the outputs list, and the per-target cache/status fields.

Honest limitation: version-2 jobs do **not** accept the version-1 plugin hooks
(`source_language`, `frontend_plugin`, `backend_plugin`, `dependency_plugin`,
`validator_plugin`) yet. Combining them with `outputs` is rejected with `unsupported_job`;
use a version-1 module job (or the CLI `--spec` form) for plugin dispatch. Cancellation of a
version-2 job is honored at the pre-conversion boundaries; the multi-output service itself
publishes atomically.

## Workspace authorization

Unattended automation can be authorized per workspace with a strict configuration file at
`<startup-root>/.universal/authorization.toml`:

```toml
schema_version = 1

[capabilities]
new_output_conversion = true

[output]
allowed_roots = ["generated"]
```

The file is an explicit operator opt-in. It can enable new-output conversion and confine writes
to the named existing directories under the startup root; every path is canonicalized and must
stay inside the workspace. The process-level `--allow-new-output` flag cannot widen a configured
restriction. The configuration cannot authorize destructive replacement, backup restore,
toolchain installation, or command execution, and the MCP client still cannot approve its own
destructive operations. Unknown fields, absolute or escaping roots, symlinked files, and
oversized configurations are rejected; writes are then disabled (fail closed) and the error is
reported in the capabilities output.

Current tools (38):

- `universal_get_capabilities`
- `universal_list_projects`
- `universal_analyze_project`
- `universal_detect_languages`
- `universal_list_targets`
- `universal_check_compatibility`
- `universal_validate_spec`
- `universal_create_plan`
- `universal_create_conversion_plan` (stable alias of `universal_create_plan`)
- `universal_get_plan`
- `universal_get_ir_summary`
- `universal_start_conversion` (new-directory DTO or module conversion; optional `source_language`/plugin selectors for version-1 module jobs, or `outputs`/`sources` for version-2 multi-output jobs; requires `--allow-new-output`)
- `universal_list_jobs`
- `universal_get_job_status`
- `universal_get_job_result`
- `universal_cancel_job`
- `universal_validate_output`
- `universal_get_conversion_report` (reads the four generated report artifacts, limits each to 1 MiB, and confines resolved paths to the requested output directory)
- `universal_get_sbom` (returns the locked workspace CycloneDX 1.5 inventory)
- `universal_get_diagnostics`
- `universal_get_validation_results` (recorded build/test statuses and diagnostics; never runs a build)
- `universal_get_provenance` (bounded provenance artifact of one output directory)
- `universal_list_plugins`
- `universal_get_plugin_info`
- `universal_toolchains`
- `universal_compare_projects`
- `universal_parse_typescript`
- `universal_list_backups`
- `universal_history` (read-only; bounded report-manifest scan under the startup root)
- `universal_inspect_transactions` (read-only; lists interrupted output transactions and their recoverability)
- `universal_get_project_inventory` (bounded multi-language inventory for a workspace path)
- `universal_get_compatibility_matrix` (N x M compatibility matrix and fail-closed preflight for selected targets)
- `universal_preview_changes`
- `universal_approve_plan`
- `universal_retry_job`
- `universal_restore_backup` (requires a matching, unexpired, one-time local approval)
- `universal_list_dependency_actions`
- `universal_install_toolchain` (fail closed; installation unavailable)

`universal_preview_changes` returns the plan ID, compatibility, file operations,
diagnostics, dependency mappings, unsupported features and IR node count without writing
anything. `universal_get_plan` reads the bounded per-user plan cache; when `path` is supplied it
recomputes that tree's source fingerprint and rejects a plan belonging to another source tree
(`plan_source_mismatch`), so a shared plan ID cannot cross workspace boundaries.
`universal_list_dependency_actions` reports the plan's dependency mappings and
diagnostics alongside an always-empty action list: no dependency is ever installed or
changed. `universal_get_validation_results` and `universal_get_provenance` read the same
bounded report bundle as `universal_get_conversion_report`, so a path outside the startup
root or an oversized artifact is rejected rather than truncated.

`universal_list_projects` includes manifest-backed candidates, resolved Cargo/npm/Yarn/pnpm
workspace members, and local Cargo/JavaScript dependency edges. pnpm `packages` patterns support
block and one-line flow scalar lists; unsupported YAML shapes and advanced glob syntax fail
explicitly.

The adapter advertises read-only resources:

- `universal://about/version`
- `universal://capabilities`
- `universal://languages`
- `universal://frameworks`
- `universal://targets`
- `universal://compatibility-matrix`
- `universal://plugins`
- `universal://toolchains`
- `universal://diagnostics/reference`
- `universal://configuration/schema`
- `universal://support-levels`
- `universal://spec`
- `universal://security/policy`

The prior `universal://security` URI remains as a compatibility alias. Workflow prompts include
`universal_migrate_existing_project`, `universal_create_project_from_spec`,
`universal_compare_conversion_targets`, `universal_review_conversion_report`, and
`universal_recover_failed_conversion`, plus the original prompt names for compatibility.
The `universal://jobs/{job_id}` resource template exposes status metadata only for the current
workspace. The approval flow supports backup restoration only: the MCP tool issues a challenge
without a token or confirmation phrase, and the user must run `universal approve <challenge-id>`
from the same workspace in a local interactive terminal. The CLI displays the exact action and
target and requires the user to type the challenge phrase. Piped/non-interactive approval and
agent-supplied `--confirm` are rejected. The challenge is workspace-scoped, expires after five
minutes, is bound to the exact canonical backup and destination, and can be consumed only once.
The MCP restore handler passes the application API's required restore confirmation only after this
separate approval has been recorded.

This is a partial MCP implementation, not the complete MCP workflow in master plan
Phase G. Jobs support the implemented DTO and module conversion subsets: DTO conversion is
TypeScript-only, while module conversion accepts TypeScript, Python, JavaScript
(JSDoc-typed) and Go sources and targets Python dataclasses, a Rust module or a Go package.
`universal_start_conversion` accepts `source_language` and the installed plugin IDs
`frontend_plugin`, `backend_plugin`, `dependency_plugin` and `validator_plugin`, and dispatches
them through the same cancellable application service the CLI uses. `source_language` and
`frontend_plugin` are mutually exclusive; plugin arguments are rejected for DTO conversion;
`backend_plugin` must match a `plugin:<id>` target in the spec (and is required for one);
unknown IDs are rejected with `plugin_not_found`, wrong plugin kinds with
`plugin_kind_mismatch`, and a dynamic target without a matching backend argument with
`plugin_dispatch_unavailable`. Plugin handles are created and dropped inside the job worker
thread, and workspace confinement, authorization and approval rules are unchanged.
An independent rmcp client acceptance test drives the Python-to-Rust workflow end to end
(discovery, analysis, compatibility, planning bound to its source tree, task with progress,
report and validation-evidence retrieval, Rust compilation, unsupported-source refusal,
cancellation, output confinement, approval rejection and restart recovery). SEP-2663 tasks, progress notifications, and form
elicitation are implemented for conversion jobs; task status is also recoverable after
restart from persisted job records. Approval challenges and approval-gated backup restore
use a separate interactive local confirmation interface. Toolchain installation, in-place
writes, and Git worktree operations remain unavailable. Resources are read-only catalogs
(toolchain versions are probed locally); prompts are static templates. No shell or
replacement tool is available.
