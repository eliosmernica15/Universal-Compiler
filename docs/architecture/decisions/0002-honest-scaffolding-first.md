# ADR 0002: Honest Scaffolding Before Semantic Translation

## Status

Accepted

## Context

No general semantics-preserving source translator is present.

## Decision

Ship deterministic structured-spec scaffolding before general translation. Any bounded
existing-project conversion pair must be explicitly labelled partial and backed by parsing,
typed source facts, lowering tests, and unsupported-case blocking. A syntax parser alone does
not justify a semantic-conversion claim.
