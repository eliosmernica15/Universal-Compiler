# Validator plugin fixture project

Inputs for the process-isolated fixture validator (`validator`,
`validator.validate`). Each file is a TypeScript source whose string literal is
copied into the generated Python output, where the fixture validator inspects
it.

- `plain.ts` - no marker; validation passes and output is published.
- `warn.ts` - `UNIVERSAL_WARN`; a non-blocking warning is recorded and output is
  published.
- `invalid.ts` - `UNIVERSAL_INVALID`; a blocking error prevents publication.
- `malformed.ts` - `UNIVERSAL_MALFORMED`; the host rejects an unknown validator
  status and publishes nothing.
- `downgrade.ts` - `UNIVERSAL_DOWNGRADE`; an error that claims
  `blocks_publication = false` still blocks.
- `escape.ts` - `UNIVERSAL_ESCAPE`; a diagnostic path outside staged output is
  rejected.

Expected behavior: only `plain.ts` and `warn.ts` publish.
