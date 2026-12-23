# ADR 0005: Native Plugins Are Trusted and Unsandboxed

## Status

Accepted as a temporary risk decision; owner acceptance of the residual risk is pending.

## Context

Dynamic plugins are arbitrary executables installed by the user. The runtime can enforce
process isolation, a cleared environment, an empty working directory, bounded messages,
deadlines, manifest/path validation and host-side validation of every response. It cannot
enforce filesystem, network or process restrictions on a native executable without an OS
sandbox. A WASI/WASM route (Wasmtime with preopened directories, no network, no process
spawning, fuel/memory/time limits) would require new dependencies (`wasmtime`,
`wasmtime-wasi`), a new bundle format and host functions, and changes to CLI dispatch.

## Decision

- Native dynamic plugins remain the only runtime option for now. They are explicitly
  **TRUSTED / UNSANDBOXED**: manifests may declare `filesystem = "none"` and no network or
  process permissions, but for a native executable those are declarations checked by the
  host, not kernel restrictions.
- Installation and removal are explicit local CLI operations with typed confirmations;
  the MCP client cannot install, remove or approve them.
- The bundle SHA-256 digest is integrity metadata only. Plugin signing (publisher
  identity) is not implemented and is not claimed.
- WASI sandboxing is deferred until the owner approves the new dependencies and the
  bundle-format/dispatch work. It must not be described as implemented before it is
  configured and tested.

## Consequences

- Users must trust every plugin they install; this is documented in `docs/PLUGINS.md`,
  `docs/PLUGIN-DEVELOPMENT.md` and `docs/THREAT-MODEL.md`.
- Provider kinds (framework frontend, build provider, formatter provider) stay
  manifest/conformance-only because dispatching them without an executor or formatting
  hook would broaden this trust boundary.
- A future sandbox requires a versioned protocol/bundle change and its own acceptance
  tests; existing plugins would need a migration path.
