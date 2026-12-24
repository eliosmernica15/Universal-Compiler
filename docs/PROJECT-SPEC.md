# Project Specification

The canonical spec is TOML. Two schema versions are accepted by
`universal-config`: schema version 1 (the executed schema for scaffold and the
current conversion paths) and schema version 2 (a conversion schema with a
repeatable output list, parsed and validated but not yet executed by the CLI or
planner).

## Schema version 1

Schema version 1 document:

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

## Schema version 2: repeatable conversion outputs

Schema version 2 replaces the fixed conversion roles with a non-empty
`[[outputs]]` list. It is parsed and validated by `universal_config::parse_spec`
(dispatches on the schema version) and `universal_config::parse_v2_spec`
(version 2 only); `universal_config::read_conversion_spec` reads it from disk.
The CLI, planner and backends consume it in a later milestone, so a version 2
document is currently a validated description, not an executed conversion.
Version 1 documents keep their current behavior.

```toml
schema_version = 2

[project]
name = "sample-app"
mode = "convert"

[sources]
selection = "all-supported"
unsupported_policy = "fail"

[conversion]
mode = "fanout"
publication = "atomic"

[[outputs]]
id = "python"
language = "python"
framework = "dataclasses"
profile = "module"
platform = "server"
directory = "python"

[[outputs]]
id = "rust"
language = "rust"
framework = "module"
directory = "rust"

[[outputs]]
id = "go"
language = "go"
framework = "module"
directory = "go"

[output]
strategy = "new-directory"
```

### Fields

Root fields are `schema_version`, `project`, `sources`, `conversion`, `outputs`
and `output`. Unknown fields are rejected at every level, exactly as in version 1.

- `[project]` (required): `name` follows the version 1 rules (non-empty after
  trimming, at most 128 characters, no control characters). `mode` is `convert`
  or `re-architect`. Scaffold specifications stay on schema version 1 because
  scaffold roles are not conversion outputs.
- `[sources]` (optional): `selection` is `all-supported` (default), `languages`
  or `components`. `languages` and `components` are arrays of at most 16 unique
  non-empty selectors (at most 128 characters each, no control characters);
  `languages` is allowed only with `selection = "languages"` and `components`
  only with `selection = "components"`. `unsupported_policy` is `fail`
  (default), `partial` or `exclude`.
- `[conversion]` (optional): `mode` is `fanout` (default) or `single`
  (`single` requires exactly one output). `publication` is `atomic` (default)
  or `per-target`.
- `[[outputs]]` (required): one or more output entries, in document order.
- `[output]` (required): `strategy` is `new-directory` or
  `separate-destination`, as in version 1.

Each `[[outputs]]` entry accepts:

- `id` (required): stable identifier, 1 to 64 characters, starting with an ASCII
  letter or digit and containing only ASCII letters, digits, `-`, `_` or `.`.
  It is unique within the document (case-sensitively).
- `language` (required): target language id, for example `python`, `rust` or
  `go`.
- `framework`, `platform`, `profile` (optional): target configuration
  identifiers, for example framework `dataclasses` or `plugin:<plugin-id>`,
  platform `server`, profile `module` or `dto`.
- `directory` (required): a safe relative output directory (see below).
- `options` (optional): a table of at most 32 target-specific options. Keys are
  1 to 64 ASCII letters, digits, `-`, `_` or `.`. Values are strings (at most
  1024 characters), booleans, integers, or arrays of at most 16 strings.

### Output directories

`directory` is relative to the selected output root and is confined to it. It
must be non-empty, at most 256 characters, use `/` as the separator, and must
not be absolute or contain a drive prefix, a backslash, empty components, `.`
or `..` components, a trailing `/`, control characters, the characters
`< > : " | ? *`, a component ending in `.` or a space, or a reserved Windows
device name (`CON`, `PRN`, `AUX`, `NUL`, `COM1`-`COM9`, `LPT1`-`LPT9`, with or
without an extension). Directories are unique case-insensitively (Windows
destinations fold case) and no output directory may be nested inside another
output's directory: every target gets its own directory.

### Target compatibility

Target languages and their profiles/frameworks come from the target descriptor
registry (`universal_config::target_descriptors`), which is queryable by
language and by compatibility (`target_descriptors_for_language`,
`matching_target_descriptors`, `compatible_target_descriptors`). Each descriptor
records a stable target id, display name, language, supported profiles,
frameworks and platforms, supported Project IR schema versions, the dependency
mapping provider, validator options, capability status, known limitations and
the conformance suite identity. Registered built-in targets are
`python-dataclasses-module`, `python-pydantic-dto`, `rust-module`,
`rust-dto-structs` and `go-module`.

An output's `language` must be known to the registry, and its optional
`profile`/`framework` must match at least one descriptor for that language;
otherwise the error lists the supported combinations. `framework =
"plugin:<id>"` selects a dynamic plugin backend and is not restricted to the
built-in descriptors. Duplicate languages are allowed when ids and directories
differ (for example one Python output per framework).

### Resource ceilings

The limits are resource bounds, not semantic target counts: any positive
number of outputs up to the ceiling is valid.

| Limit | Value |
|---|---|
| Specification size | 1 MiB |
| Outputs per specification (`MAX_OUTPUTS`) | 32 |
| Options per output (`MAX_OUTPUT_OPTIONS`) | 32 |
| Output id length (`MAX_OUTPUT_ID_CHARS`) | 64 characters |
| Output directory length (`MAX_OUTPUT_DIRECTORY_CHARS`) | 256 characters |
| Entries per source selector (`MAX_SOURCE_SELECTORS`) | 16 |
| String option length | 1024 characters |
| String-list option entries | 16 |

### Migration and compatibility policy

- Version 1 documents are still parsed by the version 1 parser and adapted in
  memory by `universal_config::adapt_v1_spec`; they are never rewritten on
  disk. In `convert`/`re-architect` mode each `[targets.<role>]` becomes an
  output whose id and directory are the role, preserving the existing
  `backend/` and `shared/` layout and every target field. Scaffold roles are
  preserved in the adapted view but produce no outputs.
- The adapter does not re-interpret a version 1 document: it performs no target
  compatibility checks, so everything the version 1 parser accepts is adapted
  with identical meaning. Target compatibility is checked only for native
  version 2 documents.
- Unknown fields are rejected in both versions; version 1 also rejects unknown
  target roles. Persisted IR, plans and caches follow ADR 0007: the current
  schema is read, older data is migrated only through an explicit tested
  migration (otherwise invalidated with a reported reason), and newer data is
  rejected with a clear error. Version 1 has no deprecation date yet.

