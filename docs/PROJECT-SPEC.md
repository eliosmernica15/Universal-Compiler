# Project Specification

The canonical spec is TOML, schema version 1:

```toml
schema_version = 1

[project]
name = "sample-app"
mode = "scaffold"

[targets.frontend]
language = "typescript"
framework = "react"
platform = "web"

[targets.backend]
language = "python"
framework = "fastapi"
platform = "server"

[output]
strategy = "new-directory"
```

Supported `project.mode` values are `scaffold`, `convert`, and `re-architect`. Scaffold is
implemented for the listed targets. Convert is implemented for the bounded DTO pairs and the
partial module pairs described below and in [`SUPPORTED-MATRIX.md`](SUPPORTED-MATRIX.md).
Re-architect and other conversion pairs fail closed. Unknown fields and target roles
are rejected. Output strategies accepted in the schema are `new-directory` and
`separate-destination`; scaffold execution requires `--output` with a new destination when that strategy is selected.

Scaffold roles currently accept only:

- `frontend`: `typescript` + `react`, optional platform `web`.
- `backend`: `python` + `fastapi`, optional platform `server`.

The frontend and backend may be used separately or together. Any unsupported combination is
rejected instead of being silently omitted.

For the partial `convert` vertical slice, use the backend target `python` + `pydantic` with a source
directory containing exported TypeScript interfaces. Only `string`, `number`, `boolean`, primitive
arrays, optional properties, unions containing a supported type plus `null`/`undefined`, and
references to other exported interfaces in the same source file or via a named relative import are
accepted. Relative imports must resolve uniquely to a scanned `.ts`/`.tsx` file (including
extensionless imports and `index.ts`/`index.tsx`). Package imports, TypeScript path aliases,
unresolved or ambiguous imports, and imports that do not name an exported interface are not
resolved. Unsupported properties fail the conversion instead of emitting approximations.
Every declaration file in the scanned TypeScript/TSX source tree must parse without syntax errors.
Interface names and property names must be supported Python identifiers, and non-property members
block conversion. Generated code is a DTO model layer, not a complete migration of application logic.

A second partial target for the same exported TypeScript interface subset is standalone Rust
structs. Select a backend target with `language = "rust"` and optional
`platform = "library"`; do not specify a framework. Primitive strings, numbers, booleans,
primitive arrays, optional properties, supported null/undefined unions, and same-file or resolved
relative-import references map to `String`, `f64`, `bool`, `Vec<T>`, `Option<T>`, and the
corresponding generated struct. Array-indirected recursion is supported; by-value recursive type
cycles block conversion. Rust keywords are emitted as raw identifiers when legal;
identifiers such as `self`, `Self`, `super`, and `crate` block conversion. The shared extractor
also requires Python-compatible identifiers, so this Rust target is intentionally narrower than
Rust's full naming rules. It emits `backend/models.rs` (or `shared/models.rs` for the shared role), not a Cargo
project. The product compiles
it only through the explicit `validate --run` command; the test suite compiles it automatically.

To generate both implementations in one operation and staged publish, keep the Pydantic
target under `[targets.backend]` and add the Rust target under `[targets.shared]`. Each role gets
its own output directory (`backend/` and `shared/`), and the combined manifest and report list
both selected targets. Conversion currently accepts only the backend role, optionally accompanied
by the shared role; each must match one of the two target combinations above.

## Semantic module conversion

A wider subset is converted through the semantic IR. The source project must contain exactly
one of the supported source languages: TypeScript/TSX, Python, JSDoc-typed JavaScript or Go
(`read_module_sources`; a project containing several source languages is refused unless the
CLI `convert --source-language` option selects one). The MCP server exposes no
source-language override. Module targets:

- `[targets.backend]` with `language = "python"`, `framework = "dataclasses"`, optional
  `platform = "server"`: a multi-file Python package under `backend/` preserving the source
  directory structure, with `__init__.py` packages, dataclasses, `Enum` classes, type aliases,
  classes, and typed functions plus relative cross-file imports.
- `[targets.backend]` (or `[targets.shared]`) with `language = "rust"`, `framework = "module"`,
  optional `platform = "library"`: a Rust module tree under the role directory with `lib.rs`,
  one file per source, cross-module `use` imports and a deterministic `Cargo.toml` for the
  crate.
- `[targets.backend]` with `language = "go"`, `framework = "module"`, `platform = "library"`:
  one flat `package backend` with `go.mod` and a small generated runtime.
- Both roles may be selected together; each target publishes in one staged operation.
- A target with `framework = "plugin:<plugin-id>"` dispatches the semantic IR to an installed
  process-isolated plugin backend (see [`PLUGINS.md`](PLUGINS.md)). Only one external backend can
  participate in one conversion, and the plugin must be installed and declare the
  `target_backend` kind.

The exact per-construct subsets are in [`SEMANTIC-COMPATIBILITY.md`](SEMANTIC-COMPATIBILITY.md);
the pair list is printed by `universal targets`. The TypeScript module frontend accepts exported
interfaces, type aliases, enums without explicit values, and functions with typed parameters and
return types; supported function bodies contain blocks, typed `let`/`const` bindings, `return`,
`if`, `while`, call expression statements, and expressions built from literals, identifiers,
parentheses, binary operators, member access, and calls to known declarations. Named types
resolve within the file or through named relative imports. Unsupported statements, expressions,
and types block conversion with a file, line, and reason; nothing is silently dropped.
