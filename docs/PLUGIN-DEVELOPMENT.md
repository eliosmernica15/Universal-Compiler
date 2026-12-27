# Plugin Developer Guide

UNIVERSAL has two independent extension surfaces. They share vocabulary but
not code, and they have different trust models.

| Surface | Runs | Stability | Use when |
|---|---|---|---|
| Compile-time API (`universal-plugin-api`) | Inside the host process | Experimental, pre-1.0 | You are building UNIVERSAL itself or an in-process conformance fixture. |
| Dynamic plugin runtime (`universal-plugin-runtime`) | Native executable over stdio, or WASI module hosted in-process by wasmtime | Protocol/API version 1 | You want to install, replace and run a plugin without rebuilding UNIVERSAL. |

This guide covers both. Everything here is implemented in this repository; the
conformance instructions use real commands.

## 1. Dynamic plugin quick start

A dynamic plugin is a directory bundle with one of two entrypoint shapes:

```text
my-plugin/                # native executable (default, TRUSTED/UNSANDBOXED)
  plugin.json
  bin/
    my-plugin

my-plugin-wasi/           # WASI module (SANDBOXED in wasmtime)
  plugin.json
  plugin.wasm
```

The entrypoint path decides the shape: a `.wasm` entrypoint runs in the WASI
sandbox and must be a WebAssembly binary module (checked at install and
discovery); anything else is treated as a native executable and spawned as a
process. Everything else about the bundle - manifest validation, path rules,
protocol, bundle identity, signatures and trust policy - is identical.

`plugin.json`:

```json
{
  "schema_version": 1,
  "id": "acme-python-frontend",
  "version": "0.1.0",
  "api_version": 1,
  "kind": "language_frontend",
  "license": "MIT",
  "entrypoint": "bin/my-plugin",
  "source": "python",
  "capabilities": ["frontend.parse"],
  "permissions": { "filesystem": "none" }
}
```

Rules enforced by the host:

- `id` is lowercase ASCII letters, digits and `-`.
- `schema_version` and `api_version` are both `1`. The wire protocol is version 1
  (`PLUGIN_PROTOCOL_VERSION`) and is carried by the request/response payloads
  described below, not by a manifest field.
- `kind` is one of `language_frontend`, `framework_frontend`, `target_backend`,
  `dependency_mapper`, `validator`, `build_provider`, `formatter_provider`.
- Frontends declare `source`; backends declare `target`; dependency mappers
  declare both. Validators, build providers and formatter providers need
  neither.
- `entrypoint` is a safe relative path inside the bundle. A `.wasm`
  entrypoint selects the WASI sandbox; any other entrypoint is a native
  executable.
- `permissions.filesystem` must be `"none"`; `network` and `process` must be
  false or absent. The manifest cannot grant capabilities the runtime does not
  implement.
- `signature` is optional. When present it is a detached Ed25519 signature
  object (see [1.1](#11-bundle-signatures-and-trust-policy)). Omitting it keeps
  the manifest valid under the permissive default.
- Bundles may not contain symlinks, are capped at 64 MiB and 4096 files, and
  `plugin.json` is capped at 64 KiB.

Install and inspect:

```text
universal plugins install path/to/my-plugin
universal plugins
universal plugins info acme-python-frontend
universal plugins conformance acme-python-frontend
universal plugins remove acme-python-frontend --allow-destructive --confirm UNIVERSAL-PLUGIN-REMOVE-CONFIRMED
```

Replacement requires `--allow-destructive --confirm UNIVERSAL-PLUGIN-REPLACE-CONFIRMED`.
Installation is atomic: the bundle is copied into a staging directory and renamed
into the user-scoped store. The MCP server can list plugins but cannot install,
remove or run conformance.

### 1.1 Bundle signatures and trust policy

A bundle may carry a detached Ed25519 signature in `plugin.json`:

```json
"signature": {
  "algorithm": "ed25519",
  "key_id": "<64 hex: sha256 of the public key>",
  "public_key": "<64 hex: 32-byte Ed25519 public key>",
  "signature": "<128 hex: 64-byte Ed25519 signature>"
}
```

The signature covers the **bundle signing digest**, not the raw bundle digest:
`bundle_signing_digest` hashes every file's relative path, length and contents,
but replaces `plugin.json` with its canonical manifest after removing the
`signature` field. A signature cannot cover itself, and adding or changing one
does not change the digest it signs. The exact signed message is
`plugin_signature_payload(digest)`:

```text
"UNIVERSAL-PLUGIN-BUNDLE-SIGNATURE-V1" + NUL byte + <64 lowercase hex digest chars>
```

Signing workflow (publisher side; any Ed25519 tool works):

1. Finish the bundle and write `plugin.json` without `signature`.
2. `let digest = bundle_signing_digest(&bundle)?;`
3. `let message = plugin_signature_payload(&digest)?;`
4. Sign `message` with your release key.
5. Set `key_id` to the SHA-256 of the raw public key (`signature_key_id`),
   `public_key` to its lowercase hex, and `signature` to the lowercase hex of
   the 64-byte signature.
6. Write the updated `plugin.json` and distribute the bundle together with a
   trust policy that lists your key.

The host verifies signatures at four points: installation (before staging),
`PluginStore::discover` (used by every load and dispatch path), the explicit
`PluginStore::verify_installed` check, and rollback before a retained bundle is
restored.

Trust policy, `.trust.json` in the plugin store root:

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
    "acme-python-frontend": {
      "pinned": ["<64-hex sha256>"],
      "keys": ["<64-hex key id>"]
    }
  }
}
```

- `schema_version` is required and must be `1`. Every other field is optional,
  so digest-only policies written before signing existed still parse.
- `require_signatures = true` fails closed: an unsigned bundle is refused. A
  policy that sets it without any `trusted_keys` is rejected when the store
  opens.
- `trusted_keys` maps `key_id` to `public_key`. The key id must equal the
  SHA-256 of the public key. When the map is non-empty, a signature by an
  unlisted key is refused.
- `plugins.<id>.pinned` keeps the original digest pinning: once any plugin entry
  exists, every plugin must be listed and match a pinned digest.
- `plugins.<id>.keys` narrows one plugin to specific keys and makes a signature
  mandatory for it even without `require_signatures`.
- With no policy file the default is permissive: unsigned bundles install, and
  a present signature is checked cryptographically but its key is not
  authenticated. That default is a documented residual risk, not a security
  guarantee.
- The policy is loaded when the plugin store is opened. A long-running process
  keeps that snapshot until it reopens the store.

What a signature proves: the private key matching `public_key` signed exactly
this bundle's signing digest, and `key_id` correctly names that key. What it
does not prove: that the key is one you intended to trust (the policy's
`trusted_keys` makes that decision), that the plugin is safe, sandboxed or
confined, or that the key was never compromised. There is no revocation or
transparency log; removing a key from the policy only affects future loads.

A digest is **not** a signature. A pinned digest matching the installed bytes
never makes an untrusted or invalid signature acceptable, and a valid signature
does not bypass digest pinning.

## 2. Wire protocol

The protocol is identical for both bundle shapes. For a native entrypoint the
host spawns it with:

- A cleared environment, except the minimal platform keys `SYSTEMROOT`,
  `WINDIR`, `TEMP`, `TMP` and `TMPDIR` when present.
- An empty temporary sandbox directory as the working directory.
- stdout connected to the protocol and stderr discarded.

For a WASI entrypoint the host hosts the module in-process with wasmtime and:

- Starts it with an empty environment and an empty argument list.
- Preopens only the plugin's own bundle directory, read-only, at guest path
  `/`.
- Feeds stdin exactly one bounded request line and then EOF; stdout is the
  protocol, bounded at 1 MiB, and stderr is discarded.
- Disables TCP, UDP and IP name lookup. Only WASI p1 host functions are
  linked, and WASI p1 has no process-spawning interface.
- Instantiates a fresh instance per request, so a WASI plugin must not rely on
  in-memory state persisting across requests; state has to travel in the
  request/response protocol.

Messages are one JSON object per line. The host writes:

```json
{"id": 1, "method": "frontend.parse", "params": {"files": [{"path": "src/models.py", "contents": "..."}]}}
```

The plugin answers on stdout:

```json
{"id": 1, "result": {"ir": {}}}
```

or:

```json
{"id": 1, "error": {"kind": "unsupported", "message": "unsupported syntax at line 3"}}
```

A response with a different `id` is ignored while waiting for the current one.
Requests and responses are capped at 1 MiB each, and the default request
timeout is 30 seconds; the deadline covers both writing the request and waiting
for the response, so a plugin that stops reading stdin cannot hang the host.
The host never buffers more than the limit for one line, even if the plugin
streams data without a newline. On timeout, oversized output, malformed JSON,
invalid UTF-8 or EOF the host terminates the child. `error.kind` is a short
plugin-defined label; the message is shown to the user.

The host does not require an initialization handshake. `manifest` is an
optional introspection method:

```json
{"id": 1, "method": "manifest"}
```

```json
{"id": 1, "result": {"schema_version": 1, "id": "acme-python-frontend", "protocol_version": 1}}
```

### 2.1 Method summary

| Kind | Method | Host entry point |
|---|---|---|
| any | `manifest` | none; diagnostic convenience |
| `language_frontend` | `frontend.parse` | `universal convert --frontend-plugin <id>` |
| `target_backend` | `backend.generate` | spec target `framework = "plugin:<id>"` |
| `dependency_mapper` | `dependency.resolve` | `universal plan/convert --dependency-plugin <id>`, wizard |
| `validator` | `validator.validate` | `universal convert --validator-plugin <id>`, wizard |
| any | `conformance.run` | `universal plugins conformance <id>` |

### 2.2 `frontend.parse`

Params:

```json
{"files": [{"path": "src/models.py", "contents": "class User:\n    id: int\n"}]}
```

Result:

```json
{
  "ir": { "metadata": {}, "modules": [] },
  "diagnostics": [],
  "features": ["python-modules"],
  "capabilities": ["frontend.parse"]
}
```

The host reads only `ir`, deserializes it strictly as the versioned semantic IR,
runs structural validation, and checks every module and span `source_id`
against the submitted file paths. Unknown fields, an invalid schema, or a span
that references a file the host did not send are rejected. The other result
fields are informational and are not trusted.

Optional multi-source scope (additive): params may carry top-level
`component_id`, `group_id`, `language_id` and `semantic_profile` identifying
the selected component/language group the `files` belong to, and the result
may carry a nested `scope` echo plus a top-level `consumed_files` array:

```json
{"files": [{"path": "src/models.py", "contents": "..."}],
 "component_id": "payments", "group_id": "payments-python",
 "language_id": "python", "semantic_profile": "python-3.11"}
```

```json
{"ir": {}, "scope": {"language_id": "python"},
 "consumed_files": ["src/models.py"], "diagnostics": [], "features": [], "capabilities": []}
```

Rules enforced by the host (`universal_plugin_api::FrontendScope`,
`validate_frontend_consumed_files`; wire adapters in
`universal_plugin_runtime`):

- Each scope field, when present, is a 1–128 byte token: no whitespace, path
  separators, drive prefixes or control characters.
- `consumed_files` entries must be safe relative paths, must match a sent
  path exactly (a case-insensitive alias counts as not sent), and must not
  duplicate or collide case-insensitively.
- Sent files missing from `consumed_files` are reported as unconsumed; a
  complete-conversion host must reject them (`FrontendConsumedFiles::
  ensure_complete`) instead of silently dropping them.
- Omitting scope and `consumed_files` entirely is the legacy shape and stays
  valid: older plugins keep working unchanged.

### 2.3 `backend.generate`

Params carry the validated IR and the plugin target:

```json
{"ir": {"metadata": {}, "modules": []}, "target": "acme-rust-backend"}
```

Result:

```json
{"files": [{"relative_path": "backend/models.rs", "contents": "pub struct User { pub id: i64 }\n"}]}
```

Every path must be relative, must not contain `..`, a drive prefix or NUL, and
must be unique on a case-insensitive filesystem. Module conversion expects paths
under `backend/`; the host re-roots them into the selected target role directory.

Optional multi-target confinement (additive): params may carry `output_id`
(the stable id of the single target output being generated) and
`output_directory` (the safe relative directory, under the staged output
root, that this output's files must stay under):

```json
{"ir": {}, "target": "acme-rust-backend", "output_id": "rust", "output_directory": "out/rust"}
```

Generate paths under that directory and optionally echo both fields at the
top level of the result:

```json
{"files": [{"relative_path": "out/rust/src/lib.rs", "contents": "..."}],
 "output_id": "rust", "output_directory": "out/rust"}
```

Rules enforced by the host
(`universal_plugin_api::validate_backend_output_confined`;
`universal_plugin_runtime::validate_backend_result_confined`):

- `output_directory` must be a safe relative path (`"."` means the output
  root); `output_id` must be a 1–128 byte token as in section 2.2.
- Every generated path must lie strictly under `output_directory`
  (segment-wise, case-insensitive, separator-normalized). A safe relative
  path outside it — even without `..` — is rejected.
- After re-rooting relative to `output_directory`, paths must be unique on a
  case-insensitive filesystem.
- Bounds: at most 1024 files, 1 MiB per file, 8 MiB total.
- Omitting both fields is the legacy shape: plain generated-path validation
  applies exactly as before.

The repository fixture (`target = "escape-output"` / `"collision-output"`,
frontend content markers `UNIVERSAL_CLAIM_UNSENT` /
`UNIVERSAL_CONSUMED_PARTIAL`) produces the bad shapes above so plugin authors
can verify that a host rejects them.

### 2.4 `dependency.resolve`

Params:

```json
{
  "protocol_version": 1,
  "source_ecosystem": "npm",
  "target_ecosystem": "pip",
  "dependencies": [
    {"ecosystem": "npm", "name": "express", "version": null, "manifest": null}
  ]
}
```

Result:

```json
{
  "protocol_version": 1,
  "plugin": {"id": "acme-resolver", "version": "0.1.0"},
  "mappings": [
    {
      "source_ecosystem": "npm",
      "source": "express",
      "source_version": "^4.18.0",
      "target_ecosystem": "pip",
      "target": "fastapi",
      "target_version": ">=0.115",
      "status": "compatible",
      "rationale": "HTTP routing maps to FastAPI; middleware needs review."
    }
  ]
}
```

`status` is one of `exact`, `compatible`, `partial`, `unavailable`,
`unsupported`. `exact`, `compatible` and `partial` require a target package.
The host rejects duplicate source entries, unknown sources, mismatched
ecosystems, unknown statuses, invalid package identities or version
constraints, and more than 512 mappings. Accepted rows are sorted, stamped with
host-assigned provenance, and merged over the built-in table; a disagreement
with a concrete built-in target emits a `dependency-mapping-conflict` warning.
Resolution never installs packages or runs package managers.

### 2.5 `validator.validate`

Params:

```json
{
  "protocol_version": 1,
  "target": "python-dataclasses",
  "files": [{"path": "backend/models.py", "contents": "class User: pass\n"}]
}
```

Result:

```json
{
  "protocol_version": 1,
  "plugin": {"id": "acme-validator", "version": "0.1.0"},
  "status": "passed",
  "diagnostics": [
    {
      "severity": "warning",
      "code": "unused-import",
      "path": "backend/models.py",
      "line": 1,
      "column": 1,
      "message": "import is never used",
      "blocks_publication": false
    }
  ]
}
```

Files are read-only content: the plugin receives no output path and no
filesystem permission. The host rejects diagnostic paths that are not in the
staged set, unknown severities or statuses, malformed codes or messages, zero
line/column values, and more than 256 diagnostics. At most 512 files, 1 MiB per
file and 8 MiB total are sent, and only UTF-8 files can be validated.

Publication policy belongs to the host:

- `status = "failed"` blocks.
- Any `error` severity blocks, even when `blocks_publication` is false.
- Any `blocks_publication = true` finding blocks.
- Permitted warnings are published and recorded in the result, manifest,
  provenance, `diagnostics.json` and `universal-report.md`.

A blocked conversion creates no destination and removes its staging directory.

### 2.6 `conformance.run`

The host sends no params and expects:

```json
{"cases": [{"name": "manifest", "passed": true}, {"name": "backend", "passed": true}]}
```

Any case whose `passed` is not true, a missing `cases` array, or a plugin error
fails the command with exit code 6. The fixture in this repository implements a
deterministic passing suite.

### 2.7 WASI sandbox limits and trust levels

`WasiPlugin::load` and `PluginRunner::open` enforce these limits for every
request (all configurable through `WasiSandboxLimits` except the message cap):

| Limit | Default | Enforced by |
|---|---|---|
| Linear memory | 256 MiB | wasmtime `StoreLimits` (growth traps) |
| CPU fuel | 10,000,000,000 units | wasmtime fuel (exhaustion traps) |
| Wall-clock time | 30 s | epoch-interruption watchdog thread |
| Protocol message | 1 MiB | bounded stdin buffer and bounded stdout pipe |

Trust levels are reported per execution path, never per file extension:
`PluginTrust::TrustedUnsandboxed` for a native process plugin and
`PluginTrust::Sandboxed` for a WASI plugin that actually runs under wasmtime.
`InstalledPlugin::entrypoint_kind()` reports only the bundle shape
(`PluginEntrypointKind::Native`/`Wasi`).

What the WASI sandbox guarantees: the guest cannot open paths outside the
read-only bundle preopen, cannot write anywhere, cannot inherit host
environment variables or arguments, cannot resolve network addresses or use
TCP/UDP, and cannot spawn processes because no such host function exists. What
it does not guarantee: protection from bugs in wasmtime itself, an independent
security review (none has been done), or persistence of in-memory state across
requests. Native plugins are not sandboxed at all.

## 3. Compile-time API

Add the crate as a path dependency in this workspace:

```toml
[dependencies]
universal-plugin-api = { path = "../../crates/universal-plugin-api" }
```

Every compile-time plugin implements `Plugin` and one or more extension traits:

```rust
use universal_plugin_api::{
    validate_manifest, GeneratedFile, LanguageFrontend, Plugin, PluginError, PluginKind,
    PluginManifest, PluginTrust, ProjectSnapshot, PLUGIN_API_VERSION,
};

struct MarkdownFrontend {
    manifest: PluginManifest,
}

impl MarkdownFrontend {
    fn new() -> Self {
        Self {
            manifest: PluginManifest {
                id: "acme-markdown-frontend".to_string(),
                version: "0.1.0".to_string(),
                api_version: PLUGIN_API_VERSION,
                kind: PluginKind::LanguageFrontend,
                source: Some("markdown".to_string()),
                target: None,
                language_or_framework_versions: vec!["CommonMark 0.31".to_string()],
                capabilities: vec!["parse-markdown".to_string()],
                license: "MIT".to_string(),
                trust: PluginTrust::ThirdParty,
                dependencies: Vec::new(),
                toolchain_requirements: Vec::new(),
                conformance_suite: vec!["parses-headings".to_string()],
            },
        }
    }
}

impl Plugin for MarkdownFrontend {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }
}

impl LanguageFrontend for MarkdownFrontend {
    type Ir = Vec<(u8, String)>; // (heading level, title)

    fn parse(&self, project: &ProjectSnapshot) -> Result<Self::Ir, PluginError> {
        let mut headings = Vec::new();
        for file in &project.files {
            if let Err(error) = file.validate_path() {
                return Err(error);
            }
            for line in file.contents.lines() {
                if let Some(title) = line.strip_prefix("# ") {
                    headings.push((1, title.to_string()));
                }
            }
        }
        Ok(headings)
    }
}

fn main() {
    let frontend = MarkdownFrontend::new();
    validate_manifest(frontend.manifest()).unwrap();
}
```

A backend implements `TargetBackend<I>` and returns `Vec<GeneratedFile>`; the
host validates those paths with `validate_generated_files`. A dependency mapper
implements `DependencyMapper` and returns `DependencyResolution` (`Direct`,
`Adapter`, `Manual` or `Unsupported`) instead of inventing an equivalent. A
validator implements `Validator`: it receives read-only `StagedFile` values and
returns a `ValidationReport` whose paths, codes, messages and bounds are checked
by `ValidationReport::validate`; `blocks_publication` applies the host policy
(error severity or an explicit blocking flag always blocks).
`FrameworkFrontend`, `BuildProvider` and `FormatterProvider` complete the
compile-time surface; provider `CommandPlan`s are validated as data and are
never executed by UNIVERSAL.

Framework frontends, build providers and formatter providers have **no runtime
dispatch**. Their manifests are installable/introspectable and their
compile-time traits are conformance-tested, but no conversion pipeline calls
them. Integrating them requires a detection contract, an allowlisted command
executor with approval, and a staged-output formatting hook respectively; see
[`PLUGINS.md`](PLUGINS.md) and the kind matrix below. Do not advertise runtime
support for them.

## 4. Conformance

The `universal-plugin-conformance` crate provides fixture runners:

- `check_frontend(&plugin, cases)` with `FrontendExpectation::{Parsed, Error}`.
- `check_backend(&plugin, cases)` with `BackendExpectation::{Generated, Error}`.
- `check_framework_frontend`, `check_dependency_mapper`, `check_validator`,
  `check_build_provider`, `check_formatter_provider` with `ExpectedOutput`.
- `check_frontend_scope(&FrontendScope)` and
  `check_frontend_consumed_files(sent, consumed, require_complete)` for the
  scoped frontend claim (section 2.2).
- `check_confined_backend(&plugin, cases)` with `ConfinedBackendCase` (which
  adds `output_directory`) and the standalone
  `check_backend_output_confined(output_directory, files)` for the confined
  backend contract (section 2.3).
- `check_signature(signature, trusted_key_ids, require_signature)` checks the
  signature encoding and key identity against a trusted key list. It cannot do
  Ed25519 verification without the bundle digest; the host runtime does that at
  install and load time.

Each runner validates the manifest, rejects an empty suite, compares exact
results, and checks generated paths. Provider commands are asserted as data and
never executed. An independently implemented integration plugin in this
repository uses only the public API; copy its structure rather than internal
host code.

## 5. Kind status matrix

| Kind | Dynamic runtime | Compile-time API | Conformance runner |
|---|---|---|---|
| `language_frontend` | Dispatched by `--frontend-plugin` | `LanguageFrontend` | Yes |
| `target_backend` | Dispatched by `plugin:<id>` target | `TargetBackend` | Yes |
| `dependency_mapper` | Dispatched by `--dependency-plugin` and wizard | `DependencyMapper` | Yes |
| `validator` | Dispatched by `--validator-plugin` and wizard | `Validator` | Yes |
| `framework_frontend` | Manifest accepted; no host dispatch | `FrameworkFrontend` | Yes |
| `build_provider` | Manifest accepted; no host dispatch | `BuildProvider` | Yes |
| `formatter_provider` | Manifest accepted; no host dispatch | `FormatterProvider` | Yes |

"Manifest accepted" means the runtime can install and introspect the bundle,
but no product pipeline calls it. Do not describe those kinds as integrated.

## 6. Security model

- Treat the source project as read-only. Plugin output is untrusted input to the
  host.
- Native dynamic plugins run as the invoking user. Process isolation, a
  cleared environment, an empty working directory and bounded messages are
  enforced, but that is not an OS-level security sandbox: native plugins are
  explicitly TRUSTED/UNSANDBOXED. Install only plugins you trust.
- WASI plugins (`.wasm` entrypoints) run in-process under wasmtime with a
  read-only bundle preopen, an empty environment, no network, no process
  spawning and fuel/memory/time/message limits (see 2.7). They are marked
  SANDBOXED only while actually running through the WASI runner. The guarantee
  rests on wasmtime's correctness and has not had an independent security
  review.
- The manifest cannot grant filesystem, network or process capabilities. The
  host rejects any manifest asking for more; for a native executable those
  fields are declarations, not kernel restrictions, while the WASI sandbox
  enforces its fixed policy independently of the manifest.
- Validators and dependency resolvers receive data over the protocol, never a
  writable output path. The host validates every returned path and value.
- Validators are read-only: a blocking finding stops publication before the
  destination exists, and a plugin cannot downgrade an error finding.
- The MCP client cannot install plugins or approve its own destructive action;
  installation and removal are local CLI operations with typed confirmations.
- Secrets in the host environment are not passed to plugin processes. Do not put
  credentials in manifests, plugin bundles or generated output.
- Bundle identity: `bundle_fingerprint` is a SHA-256 integrity digest of an
  installed bundle. It detects substitution but is not a publisher signature;
  dynamic plugin records expose it as `bundle_sha256`, and it feeds conversion
  fingerprints, manifests, provenance and reports.
- Digest pinning: an optional `.trust.json` in the plugin store pins allowed
  bundle digests per plugin id. Once present, installs of unlisted plugins or
  unpinned digests are refused, and the policy is re-checked at load time and by
  `PluginStore::verify_installed`.
- Publisher signatures: the manifest may carry an Ed25519 signature over the
  bundle signing digest, and `.trust.json` may list `trusted_keys` and set
  `require_signatures`. A signature authenticates the publisher key only when
  the policy trusts it; it does not make the native plugin sandboxed, and the
  permissive default remains a residual risk.
- Pin only digests and keys you reviewed. A digest match never substitutes for
  signature verification, and a signature never substitutes for a pinned
  digest.
- Upgrade/rollback: replacing a plugin retains up to three previous bundles under
  `.versions/<id>/` in the store. `PluginStore::history` and
  `PluginStore::rollback` expose them, and `universal plugins rollback <id>` runs
  the same operation from the CLI with a typed confirmation.

## 7. Compatibility policy

- `PLUGIN_API_VERSION`, `PLUGIN_PROTOCOL_VERSION` and
  `PLUGIN_MANIFEST_SCHEMA_VERSION` start at 1.
- A host accepts only the exact versions it implements and reports a mismatch as
  an unsupported operation; it never silently negotiates a different schema.
- Additive optional fields are preferred. Removing fields, changing meanings, or
  tightening required fields requires a version bump. The manifest `signature`
  object, the trust-policy `trusted_keys`/`require_signatures`/`keys` fields,
  the `frontend.parse` scope fields/`scope` echo/`consumed_files` claim, and
  the `backend.generate` `output_id`/`output_directory` fields are additive
  and optional: a peer that omits them keeps the legacy valid shapes.
- Dynamic manifests and plugin responses use `deny_unknown_fields`, so extra
  fields are a protocol error rather than being ignored.
- The semantic IR has its own `SEMANTIC_IR_VERSION` and strict deserialization;
  frontends must emit the version the host documents.

## 8. Troubleshooting

| Symptom | Cause and fix |
|---|---|
| `plugin ... is not installed` | Install the bundle, and check the ID with `universal plugins`. |
| `plugin ... is not a language frontend` | The manifest `kind` does not match the flag you used. |
| `plugin.json must be a regular file` | The manifest is missing, a symlink, or not a file. |
| `entrypoint ... unsafe` | Use a relative path inside the bundle without `..`. |
| `plugin did not answer within ... ms` | The plugin blocked or the default 30 s timeout is too short for its work (applies to native and WASI plugins). |
| `WASI plugin sandbox: plugin exceeded its ... fuel CPU limit` | The request does more work than the fuel budget allows; raise `WasiSandboxLimits::fuel` or reduce the work. |
| `WASI plugin sandbox: plugin exceeded its ... memory limit` | The request allocates more than the memory budget; raise `WasiSandboxLimits::memory_bytes` or stream less data. |
| `WASI plugin must export \`_start\` ...` | Build a command module (`main`), for example with `rustc --target wasm32-wasip1`. |
| `WASI entrypoint ... is not a WebAssembly binary module` | The entrypoint is a native executable named `.wasm`; rename it or ship an actual module. |
| `response exceeds the ... limit` | Stream smaller results; one message is capped at 1 MiB. |
| `plugin returned invalid semantic IR` | Emit the versioned IR schema and validate it before responding. |
| `validator referenced a path outside the staged output` | Report only paths the host sent in the request. |
| `frontend claimed a consumed file that was not sent` | Claim only exact paths from the `files` you were sent in `consumed_files`. |
| `generated file is outside its output directory` | Generate every file under the `output_directory` the host assigned to this output. |
| `dependency resolver reported duplicate mappings` | One mapping per source dependency per request. |
| `plugin ... has no signature but the trust policy requires one` | Sign the bundle or remove `require_signatures`/`keys` from the policy. |
| `signed by key ... which is not listed in trusted_keys` | Add the publisher key to the policy, or sign with a trusted key. |
| `Ed25519 signature ... does not verify` | The bundle changed after signing or the signature/key pair is wrong; re-sign the final bundle. |
| `trust policy trusted key ... does not match the SHA-256 of its public key` | Fix the key id so it is the SHA-256 of the public key. |

Run `universal plugins conformance <id>` and the repository test suite
(`cargo test --workspace --locked`) before publishing a plugin.
