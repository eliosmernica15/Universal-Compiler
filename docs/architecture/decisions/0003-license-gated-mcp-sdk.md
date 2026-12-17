# ADR 0003: MCP SDK Gated by License Policy

## Status

Accepted pending an approved SDK version/path

## Context

The strict dependency allowlist rejects Unicode-3.0 terms. `cargo-deny` found `unicode-normalization`
and `unicode-ident` in the proposed rmcp 3.15.0 dependency graph.

## Decision

Do not add an exception to the approved license list. Keep only the bounded MCP JSON-RPC stdio
subset needed for read-only analysis and spec validation. It is not equivalent to the official
SDK and does not implement resources, prompts, jobs, or the full protocol surface.

## Consequences

The project preserves the stated license policy but deviates from the MCP SDK requirement.
Replace the adapter with an approved SDK version or obtain explicit owner approval for a license
exception before broadening MCP support.
