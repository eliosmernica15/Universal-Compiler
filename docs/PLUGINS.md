# Plugins

See [`PLUGIN-DEVELOPMENT.md`](PLUGIN-DEVELOPMENT.md) for the complete developer
guide: manifest reference, wire protocol schemas, compile-time API examples,
conformance instructions, kind status matrix, security model and troubleshooting.

The current registry exposes built-in capability records for the implemented scaffold
generators, bounded TypeScript interface frontend, and DTO backends. These records support
discovery in CLI and MCP output, but are still maintained separately from trait manifests.

`universal-plugin-api` now provides experimental compile-time traits for language and framework
frontends, target backends, dependency mappers, build providers, and formatter providers. Its
manifest identifies API version, source/target, capabilities, license, trust, dependencies,
toolchain requirements, and conformance suite. An integration test implements a frontend and
backend using only that public crate API.

The API is pre-1.0 and may change. The compile-time API remains the in-process extension surface; dynamic plugins are handled by the separate process-isolated runtime below.

## Dynamic plugins

`universal-plugin-runtime` implements process-isolated dynamic plugins. A plugin is a directory bundle containing `plugin.json` and an executable entrypoint. The host never links plugin code into the UNIVERSAL process: it spawns the entrypoint as a child process, speaks a bounded newline-delimited JSON protocol (1 MiB messages, 30 s default request timeout), clears the inherited environment except a minimal platform set, runs the child in an empty sandbox directory, validates every manifest and output path, and terminates the child on timeout or protocol violation. This is process isolation, not an OS-level security sandbox: an installed executable runs with the permissions of the user who launched UNIVERSAL, so installation is explicit and manifests declare `third_party` trust.

Supported plugin kinds are language/framework frontends, target backends, dependency mappers, validators, build providers, and formatter providers. Manifests may request only `filesystem = "none"` and no network or process permissions; anything else is rejected. Bundles are capped at 64 MiB and 4096 files, may not contain symlinks, and are installed atomically into the user-scoped plugin store (`universal/plugins-v1` under the platform state directory).

```text
universal plugins                                  # built-in records + installed dynamic plugins
universal plugins info <plugin-id>
universal plugins install <bundle-path> [--allow-destructive --confirm UNIVERSAL-PLUGIN-REPLACE-CONFIRMED]
universal plugins remove <plugin-id> --allow-destructive --confirm UNIVERSAL-PLUGIN-REMOVE-CONFIRMED
universal plugins conformance <plugin-id>
```

Replacing an installed plugin and removing one require the same explicit destructive flags and typed confirmations as other destructive operations. An installed backend plugin participates in conversion when a spec target uses `framework = "plugin:<plugin-id>"`: the host sends the validated semantic IR over the protocol and accepts only generated files whose relative paths pass the same output contract as built-in backends. The MCP server exposes plugin listing and metadata only; it has no install, remove, or conformance execution tool. The universal-plugin-conformance crate remains the fixture runner for in-process plugin authors.

### Runtime protocol methods

| Method | Direction | Result |
|---|---|---|
| `manifest` | host → plugin | Plugin schema/identity record. |
| `frontend.parse` | host → plugin | Semantic IR plus diagnostics and feature claims for bounded project sources. |
| `backend.generate` | host → plugin | Generated files for validated semantic IR. |
| `dependency.resolve` | host → plugin | Mapping proposals for bounded source dependency metadata. |
| `validator.validate` | host → plugin | Findings for bounded read-only staged output. |
| `conformance.run` | host → plugin | Declared conformance cases. |

`dependency.resolve` requests carry `protocol_version = 1`, the source and target package ecosystems, and at most 512 sorted dependency records. A response must declare the same protocol version, a plugin identity, and at most 512 mappings. The host rejects unknown fields, unknown source dependencies, duplicate mappings, mismatched ecosystems, unsupported statuses, missing targets for `exact`/`compatible`/`partial`, unsafe package identities, invalid version syntax and over-long rationales. Accepted mappings are deterministic, carry host-assigned provenance (`<plugin>@<version>`), and are merged over the built-in table with a `dependency-mapping-conflict` warning when they disagree. Resolver dispatch participates in `universal plan` and in module conversion; accepted mappings appear in the conversion result, manifest, provenance, diagnostics and Markdown report. DTO conversion does not publish a dependency plan.

`validator.validate` runs after generation and before publication with at most 512 staged files, 1 MiB per file and 8 MiB total, sent as read-only content over the protocol. Validators never receive a writable output path. The host rejects paths that are not in the staged set, unknown severities or statuses, malformed codes/messages, zero line/column values, and more than 256 diagnostics. Publication policy is the host's: `status = failed`, any `error`-severity finding, or any finding with `blocks_publication = true` blocks publication, so a plugin cannot downgrade an error by clearing the flag. Warnings without the flag may be published and are recorded in the result, manifest, provenance, diagnostics and report. A blocked conversion returns an error before the destination is created and its staging directory is removed.

Use `universal plugins` to inspect the built-in records and [`SUPPORTED-MATRIX.md`](SUPPORTED-MATRIX.md)
to see which operations are actually implemented.

The bounded TypeScript exported-interface parser implements the language-frontend trait for
in-memory project snapshots. React/TypeScript and Python/FastAPI scaffold generators and the
Pydantic and Rust DTO backends implement the target-backend trait; scaffold generation invokes
these backends through manifest and output validation. Focused conformance tests cover an
independent plugin implementation, unsupported input, unsafe generated output, snapshot parsing,
syntax rejection, and generated scaffold output. The `universal-plugin-conformance` crate offers
reusable frontend and backend fixture runners that validate manifests, expected IR/error classes,
exact generated outputs, dependency-resolution results, framework detection evidence, and build or
formatter command plans. Provider command plans are validated as data and are never executed by
the conformance runner; any future executor must apply an explicit executable allowlist and
approval policy. Empty fixture suites are rejected. Plugin authors can include it as a
development dependency.

Use `universal plugins` to inspect the built-in records and [`SUPPORTED-MATRIX.md`](SUPPORTED-MATRIX.md)
to see which operations are actually implemented.
