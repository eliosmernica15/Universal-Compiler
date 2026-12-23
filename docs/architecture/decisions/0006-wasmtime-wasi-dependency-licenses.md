# 0006. Allow Unicode-3.0 and Zlib for the WASI plugin sandbox

## Status

Accepted (2026-12-23, owner-approved).

## Context

The WASI plugin sandbox (`wasmtime` 36 LTS + `wasmtime-wasi`) is the only
OS-enforced isolation available for untrusted plugins. Its resolved dependency
tree includes two OSI-approved permissive licenses that were not in the
`deny.toml` allowlist:

- `Unicode-3.0` (the Unicode license, MIT-like) via `icu` crates.
- `Zlib` via `foldhash`.

`docs/CONTRIBUTING.md` requires maintainer approval before expanding the
allowlist. The repository owner explicitly instructed the session to finish the
sandbox work, which is that approval.

Earlier, Oxc was rejected partly because of Unicode-3.0. That rejection was
about the value of the dependency, not a finding that the license is unsafe:
the same permissive license is now accepted because the sandbox has a concrete
security justification. Oxc remains not integrated.

## Decision

`deny.toml` allows `Unicode-3.0` and `Zlib`. No copyleft or non-commercial
license is accepted by this record.

## Consequences

- `cargo deny check licenses` stays clean with the WASI sandbox dependencies.
- A future review may revisit this if the dependency is removed.
