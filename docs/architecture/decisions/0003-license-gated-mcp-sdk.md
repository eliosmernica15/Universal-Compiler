# ADR 0003: MCP SDK Gated by License Policy

## Status

Accepted; SDK transport integrated using allowlisted dependency pins

## Context

The workspace license allowlist excludes Unicode-3.0. The official `rmcp` 3.15.0 crate is
Apache-2.0 and its `server` and `transport-io` features provide the SDK service and stdio
transport. Its dependency graph includes `unicode-normalization` and `unicode-ident`; current
compatible releases declare Unicode-3.0 terms, which fail the existing license policy. Older
releases `unicode-normalization` 0.1.24 and `unicode-ident` 1.0.0 are MIT/Apache-2.0 licensed and
pass the existing dependency checks.

## Decision

Use the official `rmcp` 3.15.0 service and stdio transport, and pin the two Unicode dependencies
to the compatible releases in the workspace manifest. Do not expand the license allowlist. Keep
the current tool, resource, prompt, startup-root confinement, approval boundaries, and protocol
lifecycle behavior in the `ServerHandler`. This integration does not claim SDK task or elicitation
support.

## Consequences

The official SDK now owns stdio framing, JSON-RPC dispatch, and protocol negotiation, with a
handler-side guard retaining the initialized-notification boundary. The exact Unicode pins must
remain until their license metadata is compatible with the workspace allowlist. Recheck the
resolved graph and `cargo-deny` when updating rmcp or either pin.

## Amendment (2026-12-23)

SEP-2663 tasks, progress notifications and MRTR form elicitation are now implemented for
conversion jobs (see `docs/MCP.md` and `docs/implementation/BUILD_PLAN.md`). The original
statement that task/elicitation support was not claimed described the integration at the time.
The license-pin decision and its consequences are unchanged.
