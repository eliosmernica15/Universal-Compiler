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
