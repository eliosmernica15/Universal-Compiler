# Plugins

The current registry exposes built-in capability records for the implemented scaffold
generators, bounded TypeScript interface frontend, and DTO backends. These records support
discovery in CLI and MCP output, but are still maintained separately from trait manifests.

`universal-plugin-api` now provides experimental compile-time traits for language and framework
frontends, target backends, dependency mappers, build providers, and formatter providers. Its
manifest identifies API version, source/target, capabilities, license, trust, dependencies,
toolchain requirements, and conformance suite. An integration test implements a frontend and
backend using only that public crate API.

The API is pre-1.0 and may change. There is no dynamic native-library loading, WASM runtime, or
plugin installation. External plugin code would execute with the permissions of the UNIVERSAL
process, so runtime loading remains unavailable rather than implied safe.
Build and formatter traits return command plans as data only; the API does not execute them.
Any future executor must apply an explicit executable allowlist and approval policy.

The bounded TypeScript exported-interface parser implements the language-frontend trait for
in-memory project snapshots. React/TypeScript and Python/FastAPI scaffold generators and the
Pydantic and Rust DTO backends implement the target-backend trait; scaffold generation invokes
these backends through manifest and output validation. Focused conformance tests cover an
independent plugin implementation, unsupported input, unsafe generated output, snapshot parsing,
syntax rejection, and generated scaffold output. The `universal-plugin-conformance` crate offers
reusable frontend and backend fixture runners that validate manifests, expected IR/error classes,
exact generated outputs, dependency-resolution results, framework detection evidence, and build or
formatter command plans. Provider command plans are validated as data and are never executed by
the conformance runner. Empty fixture suites are rejected. Plugin authors can include it as a
development dependency; runtime loading remains unavailable. Any future runtime loading must
define version compatibility, capabilities, trust, toolchain requirements, and conformance before
it is considered. WASM support would require a separately reviewed capability and permission model.

Use `universal plugins` to inspect the built-in records and [`SUPPORTED-MATRIX.md`](SUPPORTED-MATRIX.md)
to see which operations are actually implemented.
