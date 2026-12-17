# ADR 0004: Bounded TypeScript DTO Conversion Slices

## Status

Accepted

## Context

The approved dependency policy excludes Unicode-3.0 terms. The Oxc and official MCP SDK
dependency graphs inspected during implementation did not meet that policy, so the existing
Tree-sitter TypeScript/TSX parser is syntax-only. It does not provide symbol resolution or
semantic type checking.

The roadmap calls for a first and second vertical slice. A broad source translator would be
unsupported by the available semantic evidence.

## Decision

Keep the first conversion slice to exported TypeScript interfaces with primitive properties,
lowered to Pydantic DTOs. Add standalone Rust structs as a second backend over the same small
source subset rather than implying general TypeScript semantics or adding an unaudited parser.
Resolve named interface types only within the same file or from explicit named relative imports
that uniquely resolve to scanned TypeScript/TSX files.

Both pairs are reported as partial. Syntax errors, unsupported members and types, duplicate
declarations/properties, inheritance, generic interfaces, readonly properties, and unsafe target
identifiers block generation. The Rust backend is compiled in focused tests; the CLI exposes a
fixed, confirmation-gated Rust compile check for generated models.

## Consequences

- The source model is target-neutral; each backend maps primitive and optional property types
  independently. The current extractor still restricts names to its ASCII Python-compatible
  identifier subset.
- Relative named imports must identify an exported interface in a unique scanned module. Package
  imports, TypeScript path aliases, unresolved/ambiguous modules, and other import forms do not
  provide resolution evidence.
- This is DTO-shape generation, not translation of functions, runtime behavior, application
  architecture, or dependency graphs.
- The Rust output is a standalone `models.rs` file, not a Cargo application.
- Broader conversion requires a semantic frontend, richer IR, and pair-specific conformance
  fixtures before its support status can change.
