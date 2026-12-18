# Dependency-resolver plugin fixture project

Inputs for the process-isolated fixture resolver (`dependency_mapper`,
`dependency.resolve`).

- `valid/` inventories two npm dependencies. The fixture maps `express` to
  `fixture-express-<target ecosystem>` with status `compatible` and reports
  `unknown-package` as `unavailable`.
- `malformed/` triggers a deliberately malformed resolver response, which the
  host must reject without publishing output.

Expected behavior: the valid mapping appears in the plan, conversion result,
manifest, provenance, diagnostics and report; the malformed response exits
with an unsupported-operation error and no destination.
