# Plugins

See [`PLUGIN-DEVELOPMENT.md`](PLUGIN-DEVELOPMENT.md) for the complete developer
guide: manifest reference, wire protocol schemas, compile-time API examples,
conformance instructions, kind status matrix, security model and troubleshooting.

The current registry exposes built-in capability records for the implemented scaffold
generators, bounded TypeScript interface frontend, and DTO backends. These records support
discovery in CLI and MCP output, but are still maintained separately from trait manifests.

`universal-plugin-api` now provides experimental compile-time traits for language and framework
frontends, target backends, dependency mappers, validators, build providers, and formatter
providers. Its
manifest identifies API version, source/target, capabilities, license, trust, dependencies,
toolchain requirements, and conformance suite. An integration test implements a frontend and
backend using only that public crate API.

The API is pre-1.0 and may change. The compile-time API remains the in-process extension surface; dynamic plugins are handled by the separate process-isolated runtime below.

## Dynamic plugins

`universal-plugin-runtime` implements dynamic plugins as directory bundles containing `plugin.json` and an entrypoint. Two bundle shapes are supported and share the same manifest, path, protocol and identity validation:

- **Native executable** (the default): the host never links plugin code into the UNIVERSAL process. It spawns the entrypoint as a child process, speaks a bounded newline-delimited JSON protocol over stdio (1 MiB messages, 30 s default request timeout), clears the inherited environment except a minimal platform set, runs the child in an empty sandbox directory, validates every manifest and output path, and terminates the child on timeout or protocol violation. This is process isolation, not an OS-level security sandbox: an installed executable runs with the permissions of the user who launched UNIVERSAL. Native plugins are **TRUSTED/UNSANDBOXED**.
- **WASI module**: an entrypoint ending in `.wasm` is hosted in-process by wasmtime with WASI p1 instead of being spawned. Only the plugin's own bundle directory is preopened, read-only, at guest path `/`; the environment and argument list are empty; TCP, UDP and IP name lookup are disabled; and the only linked host functions are WASI p1, which has no process-spawning interface. Each request runs in a fresh instance bounded by fuel (default 10 billion instruction units), linear memory (default 256 MiB), a wall-clock timeout (default 30 s) and the same 1 MiB message limit. WASI plugins are **SANDBOXED** while they actually run under wasmtime.

The entrypoint path decides the shape: a `.wasm` entrypoint is the WASI shape (its WebAssembly header is validated at install and discovery time), every other entrypoint stays a native process plugin. `universal_plugin_runtime::PluginRunner` opens either shape from an installed bundle and reports its trust level through `PluginTrust`; `PluginProcess` remains the native path and always reports `TRUSTED/UNSANDBOXED`.

Manifests may name seven kinds, but only four are dispatched by the product pipeline: language frontends, target backends, dependency mappers and validators. Framework frontends, build providers and formatter providers are accepted for installation/introspection and supported by the compile-time API/conformance crate only; see the provider deferral below. Manifests may request only `filesystem = "none"` and no network or process permissions; anything else is rejected. Bundles are capped at 64 MiB and 4096 files, may not contain symlinks or junctions, and are installed atomically into the user-scoped plugin store (`universal/plugins-v1` under the platform state directory). A manifest may carry an optional Ed25519 `signature`; when present it is verified at install and load time, and a `.trust.json` policy can require one (see the trust model below).

```text
universal plugins                                  # built-in records + installed dynamic plugins
universal plugins info <plugin-id>
universal plugins install <bundle-path> [--allow-destructive --confirm UNIVERSAL-PLUGIN-REPLACE-CONFIRMED]
universal plugins remove <plugin-id> --allow-destructive --confirm UNIVERSAL-PLUGIN-REMOVE-CONFIRMED
universal plugins rollback <plugin-id> --allow-destructive --confirm UNIVERSAL-PLUGIN-ROLLBACK-CONFIRMED
universal plugins conformance <plugin-id>
```

Replacing an installed plugin and removing one require the same explicit destructive flags and typed confirmations as other destructive operations. An installed backend plugin participates in conversion when a spec target uses `framework = "plugin:<plugin-id>"`: the host sends the validated semantic IR over the protocol and accepts only generated files whose relative paths pass the same output contract as built-in backends. The MCP server exposes plugin listing and metadata only; it has no install, remove, or conformance execution tool. The universal-plugin-conformance crate remains the fixture runner for in-process plugin authors.

Replacing a plugin retains the previous bundle in a hidden version history inside the store (`.versions/<plugin-id>/`, at most three bundles, excluded from discovery). `universal_plugin_runtime::PluginStore::history` lists them and `universal plugins rollback <plugin-id>` (or `PluginStore::rollback`) restores the newest one; the bundle being rolled back from is retained too, so a second rollback returns to it. Rollback requires `--allow-destructive` and the exact `UNIVERSAL-PLUGIN-ROLLBACK-CONFIRMED` confirmation, like the other destructive plugin operations.

### Trust model: digest pinning and publisher signatures

A plugin bundle has two independent identities:

- **Integrity digest** (`bundle_fingerprint`): SHA-256 over every bundle file. It proves a bundle is byte-identical to a reviewed artifact, not who built it.
- **Publisher signature** (optional `signature` object in `plugin.json`): a detached Ed25519 signature over the bundle signing digest (`bundle_signing_digest`). It proves that the holder of a private key approved those bytes, but only when the verifier trusts the matching public key.

A matching digest never validates a signature, and a valid signature never exempts a bundle from digest pinning: both checks run independently.

The manifest signature is optional and backwards compatible:

```json
"signature": {
  "algorithm": "ed25519",
  "key_id": "<64 hex: sha256 of the public key>",
  "public_key": "<64 hex: 32-byte Ed25519 public key>",
  "signature": "<128 hex: 64-byte Ed25519 signature>"
}
```

The signing digest commits to every bundle file and to the canonical manifest with the `signature` field itself excluded (a signature cannot cover itself). The exact message is the domain separator `UNIVERSAL-PLUGIN-BUNDLE-SIGNATURE-V1\0` followed by the 64 lowercase hex characters of the signing digest; `plugin_signature_payload` produces it.

Both policies are enforced by the optional `.trust.json` file in the plugin store root:

```json
{
  "schema_version": 1,
  "require_signatures": true,
  "trusted_keys": {
    "<64-hex key id>": {
      "public_key": "<64-hex Ed25519 public key>",
      "label": "release key"
    }
  },
  "plugins": {
    "fixture-plugin": {
      "pinned": ["<64-hex sha256>", "<other allowed sha256>"],
      "keys": ["<64-hex key id>"]
    }
  }
}
```

- `schema_version` is required and must be `1`; every other field is optional, so a digest-only policy written before signing existed keeps working.
- With no policy file, installation is permissive (the default, and a recorded residual risk): unsigned bundles are accepted, and a present signature is still verified cryptographically but its key is not authenticated.
- `plugins` entries pin bundle digests. Once the object is non-empty, every install or replace must name a listed plugin and match one of its pinned digests. Unlisted plugins and mismatched digests are refused before staging.
- `require_signatures = true` refuses any bundle without a valid signature by a trusted key. A policy that requires signatures but lists no `trusted_keys` is rejected when the store opens, rather than silently accepting nothing.
- `trusted_keys` maps a key id to its public key; the key id must equal the SHA-256 of the public key. A non-empty list is a signature requirement by itself: an unsigned bundle is refused even without `require_signatures`, and a signature by an unlisted key is refused.
- `plugins.<id>.keys` narrows one plugin to specific trusted keys and makes a signature mandatory for that plugin even without the global flag.
- `PluginStore::verify_installed` recomputes an installed bundle's digest and re-checks the policy, so post-install substitution is detectable.
- `PluginStore::discover`, which every load and dispatch path uses, enforces the policy again. A bundle tampered with after installation is therefore refused when it is loaded, not only when it was installed.
- A rollback target is checked against the current policy before it is restored.
- The policy file is read when the plugin store is opened; a long-running process keeps the policy it loaded until it reopens the store. Only a truly absent policy file is permissive: a link (including a dangling one), a directory or unreadable JSON at `.trust.json` makes opening the store fail closed.
- Pin a digest and a key only after reviewing them. Multiple digests allow a deliberate upgrade window; remove old pins afterwards.

What a signature proves: the signature was produced by the private key matching `public_key` over the exact signing digest, and `key_id` names that public key. What it does not prove: that the key belongs to the publisher you intended (that is the policy's `trusted_keys` decision), that the bundle is safe or sandboxed, that the plugin process is confined, or that the key was never stolen. There is no revocation or transparency log; removing a key from the policy is the only revocation, and it affects future loads only. The permissive default remains the main residual risk: without a policy, authenticity is not established.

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

### Scoped frontends and confined backends (multi-source / multi-target)

Two additive, backwards-compatible protocol extensions support one selected
source component/group per frontend dispatch and one confined target output
per backend dispatch. Neither changes the frame (`id`/`method`/`params`/
`result`), the versions, or the trust distinction: native plugins stay
**TRUSTED/UNSANDBOXED** and WASI plugins stay **SANDBOXED** while hosted by
wasmtime; the new fields carry data and paths, never filesystem grants.

`frontend.parse` params may carry optional top-level scope fields identifying
the selected component/language group the sent files belong to. A nested
`"scope"` object with the same fields is also accepted by the runtime helper:

```json
{
  "files": [{"path": "src/models.py", "contents": "class User: pass\n"}],
  "component_id": "payments",
  "group_id": "payments-python",
  "language_id": "python",
  "semantic_profile": "python-3.11"
}
```

A scoped-aware frontend answers with the usual `ir` plus an optional nested
`scope` echo and a top-level `consumed_files` claim listing exactly the sent
relative paths it consumed:

```json
{
  "ir": { "metadata": {}, "modules": [] },
  "scope": {"component_id": "payments", "language_id": "python"},
  "consumed_files": ["src/models.py"],
  "diagnostics": [], "features": [], "capabilities": ["frontend.parse"]
}
```

`backend.generate` params may carry optional `output_id` (the stable id of the
single target output) and `output_directory` (the safe relative directory,
under the staged output root, that this output's files must stay under):

```json
{"ir": {}, "target": "acme-rust-backend", "output_id": "rust", "output_directory": "out/rust"}
```

The confined backend result keeps the legacy `files` shape (generated paths
include the output directory prefix) and may echo `output_id` /
`output_directory` at the top level:

```json
{"files": [{"relative_path": "out/rust/src/lib.rs", "contents": "..."}],
 "output_id": "rust", "output_directory": "out/rust"}
```

Host validation (`universal-plugin-api`, re-exported and adapted for the wire
by `universal-plugin-runtime`):

- `validate_frontend_consumed_files(sent_paths, consumed)` rejects consumed
  paths that are unsafe, duplicated, colliding case-insensitively, or not
  exactly a sent path (a case-insensitive alias is rejected as not sent).
  Sent files left unclaimed are returned in the report's `unconsumed` list —
  reported, not silently OK; `ensure_complete()` rejects partial consumption.
- `validate_backend_output_confined(output_directory, files)` rejects unsafe
  output directories and any generated path that is not strictly under the
  output directory (segment-wise, case-insensitive), any duplicate or
  case-colliding path after re-rooting, and files over the count/size bounds
  (1024 files, 1 MiB per file, 8 MiB total). It returns the files re-rooted
  relative to the output directory. `output_directory = "."` confines files
  to the output root.
- Scope fields and `output_id` must be 1–128 byte tokens without whitespace,
  path separators, drive prefixes or control characters
  (`FrontendScope::validate`, `validate_backend_output_id`).

Compatibility: every new field is optional. An old plugin that ignores scope
fields and sends no `consumed_files` keeps working (the runtime helpers
return `None` for an absent claim); an old host that reads only `ir`/`files`
tolerates the additive result fields. The CLI adapters in
`apps/universal-cli/src/main.rs` (`PluginFrontend::parse`,
`PluginBackend::generate`) currently send the legacy shapes and read only
`ir`/`files`; sending scope/output fields there is orchestrator follow-up
once the application traits carry component/output context (the runtime
builders `frontend_parse_params`/`backend_generate_params` and the validators
above are the exact helpers to call). The fixture plugin implements scoped
echo, an unsent-file claim (`UNIVERSAL_CLAIM_UNSENT` content), partial
consumption (`UNIVERSAL_CONSUMED_PARTIAL`), an output-escaping backend
(`escape-output` target) and a case-colliding backend (`collision-output`
target); runtime tests prove the host helpers reject each bad shape.

## Provider kinds (framework frontend, build provider, formatter provider)

These three kinds are **not dispatched at runtime**. Their manifests can be
installed and inspected, and their compile-time traits and conformance runners
exist, but no product pipeline calls them. This is a deliberate deferral, not a
missing test:

- **Framework frontend** would have to influence project/framework planning and
  generated output. Framework detection is currently built into
  `universal-project`; wiring a plugin would require a new detection contract
  and changes in `apps/universal-cli/src/main.rs` and
  `crates/universal-application`, which are outside this bundle.
- **Build provider** would return a constrained typed build plan. The product
  must never give a plugin arbitrary shell execution; no allowlisted executor
  with an approval policy exists yet, so only the data-validation half
  (`CommandPlan`) is implemented.
- **Formatter provider** would operate on staged output only. The only
  post-generation hook today is the read-only validator; there is no
  pre-publication formatting hook that could apply validated file changes.

Until an executor with an explicit executable allowlist and approval policy is
implemented, these kinds remain manifest/conformance-only. Do not describe them
as integrated.

## Security posture and sandboxing

Native dynamic plugins are **TRUSTED / UNSANDBOXED**. The host enforces process
isolation, a cleared environment, an empty working directory, bounded messages
and deadlines, manifest/path validation, and host-side validation of every
plugin response. It does **not** provide an OS sandbox: a native plugin runs
with the filesystem, network and process rights of the invoking user.
Manifest permission fields are declarations checked by the host, not kernel
restrictions.

WASI plugins (`.wasm` entrypoints) are **SANDBOXED** while hosted by
`WasiPlugin`/`PluginRunner`: wasmtime executes the module in-process under WASI
p1 with only the plugin's own bundle directory preopened read-only, an empty
environment and argument list, TCP/UDP/IP-name-lookup disabled, and a host-call
surface that has no process-spawning interface. Fuel, linear memory, wall-clock
time and the 1 MiB protocol limit bound every request. This is a strong
capability sandbox, not a formal proof: it relies on wasmtime's correctness, so
a runtime vulnerability could still escape it. Installing a `.wasm` bundle does
not sandbox anything by itself; the guarantee applies when the plugin actually
runs through the WASI runner, which is what `PluginTrust::Sandboxed` reports.
The native process path is unchanged and is never described as sandboxed.

Bundle integrity: `universal_plugin_runtime::bundle_fingerprint` (and
`InstalledPlugin::fingerprint`) computes a SHA-256 identity over the installed
bundle. It detects substitution or corruption but is not a signature. The digest is
reported in dynamic plugin records (`bundle_sha256`) and participates in conversion
config fingerprints, manifests, provenance and reports. Optional trust policy
(`.trust.json`, described above) turns the digest into an enforced install and
load policy and can require Ed25519 publisher signatures; without a policy file no
pinning or signature authentication is applied. Signatures cover
`bundle_signing_digest`, which excludes the signature field itself, so a signature
can never be validated merely because a digest matches.

Use `universal plugins` to inspect the built-in records and [`SUPPORTED-MATRIX.md`](SUPPORTED-MATRIX.md)
to see which operations are actually implemented.

The bounded TypeScript exported-interface parser implements the language-frontend trait for
in-memory project snapshots. React/TypeScript and Python/FastAPI scaffold generators and the
Pydantic and Rust DTO backends implement the target-backend trait; scaffold generation invokes
these backends through manifest and output validation. Focused conformance tests cover an
independent plugin implementation, unsupported input, unsafe generated output, snapshot parsing,
syntax rejection, and generated scaffold output. The `universal-plugin-conformance` crate offers
reusable frontend, backend, validator and provider fixture runners that validate manifests,
expected IR/error classes, exact generated outputs, dependency-resolution results, framework
detection evidence, validation reports, and build or formatter command plans. Provider command plans are validated as data and are never executed by
the conformance runner; any future executor must apply an explicit executable allowlist and
approval policy. Empty fixture suites are rejected. Plugin authors can include it as a
development dependency. The conformance crate also offers `check_signature`, which validates a
manifest signature's encoding and key identity against a trusted key list; it cannot perform the
Ed25519 verification, which needs the bundle digest and runs in the host runtime.
