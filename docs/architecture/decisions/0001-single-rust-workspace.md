# ADR 0001: Single Rust Workspace

## Status

Accepted

## Context

UNIVERSAL requires a shared compiler application service between CLI and MCP.

## Decision

Use one Cargo workspace and one native `universal` executable. CLI and MCP adapters share
`universal-application` services.

## Consequences

CLI behavior and MCP behavior use the same discovery and planning types. External dynamic plugin
loading is excluded from the initial implementation.

## Amendment (2026-12-23)

Dynamic plugins were added later as process-isolated executables
(`universal-plugin-runtime`), never linked into the UNIVERSAL process; the original
exclusion applies only to the initial implementation. The one-workspace, one-executable
decision is unchanged.
