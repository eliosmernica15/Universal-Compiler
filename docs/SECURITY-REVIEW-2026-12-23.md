# Security Review - 2026-12-23

**Status:** internal fresh-eyes review of the newest attack surfaces, with
evidence and adversarial tests.

> **This is an internal review, not an independent external audit.** It was
> performed by an AI reviewer working inside the repository, against the code
> and tests in this workspace. It is not a third-party security assessment, and
> no independent external review has been completed. Claims below are limited
> to what was read, probed or tested in this environment.

## Scope

Snapshot: UNIVERSAL Rust workspace, version 0.2.0, Windows x86_64 (MSVC), Rust
1.99.1. The workspace is being modified concurrently by other work lanes, so
line numbers are approximate; function names are authoritative.

The five newest surfaces named for this review:

1. **Plugin bundle signing and trust-policy parsing** -
   `crates/universal-plugin-runtime/src/lib.rs`,
   `crates/universal-plugin-api/src/lib.rs` (`PluginSignature`),
   `apps/universal-cli/src/main.rs` (`plugin_store`, `dynamic_*` dispatch).
2. **Persistent per-file output cache** -
   `crates/universal-application/src/module_conversion.rs`
   (`module_output_disk_*`, `module_file_disk_*`, `module_incremental_index`,
   `plan_target_outputs`, `assemble_planned_output`) and
   `crates/universal-application/src/lib.rs` (`plan_cache_root`,
   `write_plan_cache_entry`).
3. **MCP plugin dispatch** - `apps/universal-cli/src/main.rs`
   (`ConversionPluginOptions`, `conversion_plugin_options`,
   `preflight_plugin_selection`, the conversion worker) and the
   `universal_start_conversion` tool schema.
4. **Java source frontend** - `crates/universal-project/src/java_semantic.rs`,
   reached through `convert --source-language java`.
5. **SBOM/attestation inputs** - `generate_sbom`/`sbom_serial_number` in
   `apps/universal-cli/src/main.rs`, `apps/universal-cli/tests/sbom.rs`, and the
   release workflow's SBOM/attestation steps (read-only).

## Method

- Read-only review of the code paths above, including their tests.
- Manual black-box probes with the built `universal` binary (Java conversion,
  cache hit/miss, trust-policy errors, forged signatures, deep nesting,
  oversized and invalid-UTF-8 sources).
- Nine new adversarial tests in `apps/universal-cli/tests/adversarial.rs`,
  driving the real CLI (and the real MCP stdio server for the dispatch test).
- `cargo audit` and `cargo deny check` at the snapshot.
- Review of the only first-party `unsafe` functions (none are in the reviewed
  surfaces; the inventory is unchanged - four functions in
  `apps/universal-cli/src/main.rs`).

## Findings summary

| ID | Severity | Status | Finding |
|---|---|---|---|
| M-1 | Medium | **Fixed** | Shared temporary directory is trusted for cache state |
| L-1 | Low | Fixed | SBOM purl is not encoded or name-validated |
| L-2 | Low | Fixed | SBOM root component selected by name and version only |
| L-3 | Low | Fixed | Oversized source is reported as an internal error (exit 10) |
| L-4 | Low | Fixed | A dangling trust-policy link silently disables the policy |
| L-5 | Low | Fixed | `trusted_keys` without `require_signatures` accepts unsigned bundles |
| I-1 | Informational | Accepted | Load-to-spawn TOCTOU after signature verification |
| I-2 | Informational | Accepted | One tampered plugin blocks discovery of all plugins |
| I-3 | Informational | Accepted | MCP plugin selectors share the user's plugin trust |

No **critical** or **high** finding was identified on the reviewed surfaces.

The remediation dispositions below were applied in the same review cycle. Each
fixed finding names the change and the automated test that now covers it.

## Findings

### M-1 (Medium, fixed) - Shared temporary directory is trusted for cache state

**Where:** `crates/universal-application/src/lib.rs` (`plan_cache_root`,
`write_plan_cache_entry`); `crates/universal-application/src/module_conversion.rs`
(`module_output_disk_root`, `module_file_disk_root`,
`migrate_module_output_disk_schema`, `migrate_module_file_disk_schema`);
`apps/universal-cli/src/main.rs` (`read_cached_plan` reads the same root).

**Description:** All persistent cache levels live under
`std::env::temp_dir()/.universal-cache`. Nothing checks that the root is owned by
the current user, has private permissions, or is not a pre-created symlink. On
Windows and macOS the temporary directory is per-user, but on Unix a normal
`TMPDIR`-less session uses `/tmp`, which every local user can write to.

A local attacker who creates `/tmp/.universal-cache` before the victim can:

- read and rewrite cache entries (the victim's process will happily write into
  directories the attacker owns);
- plant `module-output/schema.json` (or `files/schema.json`) as a symlink, so
  the victim's `fs::write` in the schema-migration path overwrites an arbitrary
  victim-writable file with known JSON content;
- poison per-file or whole-target entries. Entries are validated against
  digests stored *in the same entry*, so a rewritten entry is internally
  consistent and is reused on the next identical conversion. On a full hit the
  output is published without regeneration or comparison, so attacker-chosen
  generated source can enter the user's build.

**Evidence:** code reading; the validation logic in
`module_output_disk_lookup`/`module_file_disk_lookup` recomputes digests from
the entry itself, and `TargetOutputCache::Planned` with `hits == planned.len()`
returns `GeneratedTarget::Reused` without calling the backend. The plan cache is
less exposed because a cached plan is compared with a freshly computed one, but
it shares the same root. The new cache tests isolate themselves with private
`TMPDIR`/`TMP`/`TEMP` directories, which also demonstrates that the cache root
is entirely path-driven.

**Disposition: FIXED (2026-12-23).** The cache root stays at
`<temp>/.universal-cache` (so separate processes still share entries) but is now
validated before any use: `universal_application::persistent_cache_root`
(`crates/universal-application/src/lib.rs`) accepts it only when it is a real
directory (`symlink_metadata`, never following a link), is private to the user
(Unix: tightened to and verified as 0700, which only succeeds for the owner;
Windows: canonical path must equal itself, so junctions are refused), and is
writable by this process (an ownership probe, which fails for a directory owned
by another user). Any pre-created hostile path makes every persistent cache
level bypass itself instead of being trusted. Schema metadata is no longer
written with `fs::write`: `write_cache_file_atomically` writes a fresh
`create_new` temporary file and renames it over the destination, so a planted
`schema.json` symlink is replaced, never followed. The plan command reports
`cache-untrusted` and the module caches record a bypass in that case.

**Test evidence:** `adversarial.rs::pre_created_shared_cache_directory_is_never_trusted`
(planted directory link and plain file are refused; the attacker directory stays
empty; conversion still succeeds; after removing the hostile path two separate
CLI processes reuse the cache), `universal-application`
`tests::shared_cache_directory_must_be_private_and_unlinked`,
`tests::cache_metadata_writes_never_follow_a_planted_link`, and the existing
cross-process reuse test `adversarial.rs::persistent_output_cache_is_verified_before_reuse`.

**Residual:** a racing local attacker who can swap the directory between the
validation and a later write is not fully excluded without handle-relative
(`openat`) cache I/O; the root is re-validated once per process. Same-user
attackers remain out of scope.

### L-1 (Low, fixed) - SBOM purl is not encoded or name-validated

**Where:** `apps/universal-cli/src/main.rs`, `generate_sbom` (component
closure).

**Description:** Each component's purl is built by raw interpolation:
`format!("pkg:cargo/{}@{}", package.name, package.version)`. A lockfile package
name containing purl delimiters (`@`, `#`, `?`, `/`, `%`) produces a purl that
names a different or malformed package. The surrounding JSON is safe - every
value is emitted through `serde_json`, so there is no injection into the SBOM or
the attestation document - but consumers that parse purls can be misled.

**Evidence:** code reading. The SBOM is generated from a lockfile embedded with
`include_str!`, so a malicious lockfile cannot be driven through the CLI
black-box; this is why no adversarial CLI test was added.

**Suggested fix:** percent-encode each purl component per the purl
specification, or reject names outside Cargo's `[A-Za-z0-9._-]` before emitting.

**Disposition: FIXED (2026-12-23).** `cargo_purl` now builds every component with
`purl_encode_segment`: unreserved characters stay literal, `:` is allowed only in
the version segment, and every other byte is `%XX` (including UTF-8 bytes), so
`@`, `#`, `?`, `/` and `%` in a lockfile name cannot change the purl's meaning.
Both the component list and the root package use it.

**Test evidence:** `apps/universal-cli/src/main.rs`
`tests::sbom_purl_components_are_percent_encoded`; the end-to-end SBOM shape is
covered by `apps/universal-cli/tests/sbom.rs` and
`adversarial.rs::sbom_output_is_deterministic_with_a_stable_serial_number`.

### L-2 (Low, fixed) - SBOM root component selected by name and version only

**Where:** `apps/universal-cli/src/main.rs`, `generate_sbom` (root search).

**Description:** The root is found with
`package.name == "universal-cli" && package.version == env!("CARGO_PKG_VERSION")`.
A duplicate entry with the same name and version but a different source could
become the root, changing which dependency graph is included in the attested
SBOM.

**Evidence:** code reading; requires control over `Cargo.lock` at build time,
where an attacker already influences the build, so this is defense in depth.

**Suggested fix:** also require `source` to be absent (the workspace package)
and reject duplicate matches.

**Disposition: FIXED (2026-12-23).** `select_sbom_root` matches on name,
version **and** the absence of a lockfile `source` (the workspace package), and
refuses both "no match" and "more than one match" instead of picking one.

**Test evidence:** `apps/universal-cli/src/main.rs`
`tests::sbom_root_is_the_workspace_package_not_a_name_version_duplicate`
(a registry duplicate never wins, two workspace entries are refused, no
workspace entry is an error).

### L-3 (Low, fixed) - Oversized source is reported as an internal error

**Where:** `apps/universal-cli/src/main.rs`, module-conversion error mapping
(`_ => (EXIT_INTERNAL_ERROR, ...)`); error originates in
`universal_project::read_project_sources`.

**Description:** A 2.2 MiB Java source exits with code `10`
(`EXIT_INTERNAL_ERROR`) and "directory traversal failed: source file exceeds
the 2097152-byte limit", while other input refusals exit `3`. An `ApplicationError::Project`
from untrusted input falls into the catch-all mapping. No output is published,
so this is a classification/UX issue rather than a security failure.

**Evidence:** `adversarial.rs::deeply_nested_and_oversized_java_sources_are_refused_without_output`
asserts the refusal and absence of output; the exit code was observed manually
as 10.

**Suggested fix:** map project-scan errors caused by user input to
`EXIT_FAILED_PREFLIGHT` (4) or `EXIT_UNSUPPORTED` (3).

**Disposition: FIXED (2026-12-23).** Both conversion error maps in
`run_convert` now send `ApplicationError::Project` (source reading and input
bounds from untrusted sources) to `EXIT_FAILED_PREFLIGHT` (4) instead of the
internal-error catch-all; the message is unchanged.

**Test evidence:**
`adversarial.rs::deeply_nested_and_oversized_java_sources_are_refused_without_output`
now asserts exit code `4` for the 2.2 MiB Java source (and still asserts the
refusal message and that no output is published).

### L-4 (Low, fixed) - A dangling trust-policy link silently disables the policy

**Where:** `crates/universal-plugin-runtime/src/lib.rs`, `PluginStore::open`
(`policy_path.exists()`).

**Description:** `Path::exists` follows links and returns false for a dangling
symlink. If `.trust.json` is a dangling link (for example after a configuration
file was moved), the store silently falls back to the permissive default policy
instead of failing closed. A directory or a link to an existing file is refused
by `PluginTrustPolicy::load`.

**Evidence:** code reading; the directory case is covered by
`adversarial.rs::malformed_or_redirected_trust_policies_fail_closed`.

**Suggested fix:** use `symlink_metadata`: absent means permissive; any existing
entry must be a regular file and must parse.

**Disposition: FIXED (2026-12-23).** `PluginStore::open` now inspects the policy
path with `symlink_metadata`: `NotFound` is the only permissive case; any
existing entry is handed to `PluginTrustPolicy::load`, which refuses links,
directories and unparseable content. A dangling link therefore fails closed.

**Test evidence:** `universal-plugin-runtime/tests/runtime.rs::dangling_trust_policy_link_fails_closed`
(Unix file symlink; on Windows a junction whose target was removed), plus the
existing `trust_policy_symlinks_are_refused`,
`trust_policy_junctions_are_refused` and
`adversarial.rs::malformed_or_redirected_trust_policies_fail_closed`.

### L-5 (Low, fixed) - Trusted keys without `require_signatures` accept unsigned bundles

**Where:** `crates/universal-plugin-runtime/src/lib.rs`,
`PluginTrustPolicy::verify_bundle`.

**Description:** Listing `trusted_keys` in the policy does not by itself require
a signature; only `require_signatures` or a per-plugin `keys` restriction does.
An operator who lists trusted keys may reasonably expect unsigned bundles to be
refused. The behavior is documented in the type's comment, so this is an
operator-footgun note rather than a bypass.

**Suggested fix:** treat a non-empty `trusted_keys` map as requiring a
signature, or warn when a policy lists keys without `require_signatures`.

**Disposition: FIXED (2026-12-23).** `PluginTrustPolicy::verify_bundle` treats a
non-empty `trusted_keys` list as a signature requirement (in addition to
`require_signatures` and per-plugin `keys` restrictions), so naming a trusted
publisher never silently accepts unsigned bundles. The type and
`docs/PLUGINS.md` document the tightened semantics.

**Test evidence:** `runtime.rs::trusted_keys_without_require_signatures_still_require_a_signature`
(unsigned refused with "no signature", a valid signature by the trusted key
accepted), and the existing
`signature_from_an_untrusted_key_is_rejected_even_when_the_digest_is_pinned`.

## Informational observations

- **I-1 - Load-to-spawn TOCTOU.** A bundle is verified in
  `PluginStore::discover`, but the executable is spawned later by path in
  `PluginProcess::spawn`. A same-user attacker can replace the entrypoint in
  between. The existing threat model already records install-time TOCTOU; this
  extends it to the load-to-spawn window. Handle-based spawn would close it.
  **Disposition: accepted** - it requires a same-user attacker who can already
  rewrite the store, and handle-based spawn is recorded as future work.
- **I-2 - One tampered plugin blocks all discovery.** `discover` returns the
  first error, so a single corrupted installed bundle disables every plugin
  command and plugin dispatch until it is removed. This is fail-closed but a
  local denial of service; a per-plugin refusal would be friendlier.
  **Disposition: accepted** - fail-closed is the intended security behavior;
  the usability improvement is deferred.
- **I-3 - MCP plugin selectors share the user's plugin trust.** An MCP client
  can dispatch any installed, trusted plugin (optionally restricted by the
  trust policy), but cannot install one, cannot name an arbitrary path, and has
  no approval authority. This matches the trusted/unsandboxed plugin decision
  and should be part of its owner acceptance. **Disposition: accepted** pending
  the owner's confirmation recorded in "Owner decisions requested".

## Controls verified as sound

- **Signature format and identity:** algorithm must be exactly `ed25519`; every
  field must be exact lowercase hex of the right length; unknown and duplicate
  JSON fields are rejected; `key_id` must equal SHA-256 of the embedded public
  key both in manifests and in the trust policy; `verify_strict` rejects
  weak/small-order keys.
- **Domain separation:** the signed payload is
  `UNIVERSAL-PLUGIN-BUNDLE-SIGNATURE-V1\0` plus the signing digest, and the
  signing digest covers the bundle with the `signature` field excluded, so a
  signature cannot be replayed from another purpose and cannot cover itself.
- **Signature is not optional when present:** even with no trust policy, a
  present signature is cryptographically verified; a forged one is refused
  (tested).
- **Pinning and signatures are independent:** a matching digest never exempts a
  bundle from a signature check, and a valid signature never exempts it from a
  pinned digest.
- **Enforcement points:** install, discovery/load, and rollback all verify the
  bundle. A strict policy makes every plugin command fail closed.
- **Cache keys:** schema/environment (compiler, IR, plugin API, OS/arch),
  project name, output strategy, IR version, target role/configuration, plugin
  id/version/bundle digest, source fingerprint and IR digest are mixed into
  keys. A renamed project and a changed module (or its dependents) miss; an
  unrelated module hits (tested black-box across processes).
- **Cache payloads:** key, relative path, IR digest, per-file digests, payload
  digest and generated-path safety are re-verified; corrupt entries are
  deleted; forged traversal paths are discarded (tested).
- **MCP selectors:** ids are resolved only against installed plugins with the
  expected kind and are never joined to a path; path-like ids are simply
  `plugin_not_found`; dispatch re-discovers under the trust policy; no
  destructive action can be approved from a conversion job.
- **Java bounds:** iterative depth guard at 200 levels before lowering, 2 MiB
  per-source cap, 500 000 file cap, checked numeric parsing, and refusals leave
  no output (tested with 3 000-level nesting, a 2.2 MiB file and invalid UTF-8).
- **SBOM construction:** all values go through `serde_json`; checksums must be
  64 hex characters; the serial number is deterministic (tested).

## Tests added

In `apps/universal-cli/tests/adversarial.rs`:

1. `plugin_trust_policy_pins_digests_and_blocks_substituted_bundles`
2. `forged_or_untrusted_signatures_are_never_accepted`
3. `malformed_or_redirected_trust_policies_fail_closed`
4. `persistent_output_cache_is_verified_before_reuse`
5. `forged_cache_entries_with_traversal_paths_are_discarded`
6. `per_file_cache_invalidates_dependents_only`
7. `mcp_plugin_dispatch_rejects_wrong_kinds_and_path_like_ids`
8. `deeply_nested_and_oversized_java_sources_are_refused_without_output`
9. `sbom_output_is_deterministic_with_a_stable_serial_number`

Remediation tests added in the same cycle:

10. `pre_created_shared_cache_directory_is_never_trusted` (M-1, adversarial.rs)
11. `dangling_trust_policy_link_fails_closed` (L-4, plugin-runtime runtime.rs)
12. `trusted_keys_without_require_signatures_still_require_a_signature` (L-5, runtime.rs)
13. `shared_cache_directory_must_be_private_and_unlinked` (M-1, universal-application unit test)
14. `cache_metadata_writes_never_follow_a_planted_link` (M-1, universal-application unit test)
15. `sbom_purl_components_are_percent_encoded` (L-1, universal-cli unit test)
16. `sbom_root_is_the_workspace_package_not_a_name_version_duplicate` (L-2, universal-cli unit test)

## Verification at this snapshot

| Command | Result |
|---|---|
| `cargo test -p universal-cli --test adversarial --locked` | 18 passed, 0 failed |
| `cargo clippy -p universal-cli --tests --locked -- -D warnings` | clean |
| `rustfmt --edition 2021 --check apps/universal-cli/tests/adversarial.rs` | clean |
| `cargo audit` | exit 0, 339 locked crates, 1689 advisories, no vulnerabilities |
| `cargo deny check` | **FAILED** on licenses: `Zlib` (`foldhash`) and `Unicode-3.0` (`icu_*`) via the concurrently added `wasmtime`/`wasmtime-wasi` dependencies; advisories, bans and sources pass |

The `cargo deny` failure belongs to the concurrent WASI-sandbox work, not to
the surfaces reviewed here, but it needs a license decision: Unicode-3.0 was
previously the recorded reason to reject Oxc.

### Verification after remediation (2026-12-23)

| Command | Result |
|---|---|
| `cargo test -p universal-plugin-runtime --locked` | 40 passed, 0 failed |
| `cargo test -p universal-application --lib --locked` | 95 passed, 0 failed |
| `cargo test -p universal-cli --bin universal --test adversarial --test plugin_runtime --test sbom --locked` | 35 + 19 + 5 + 1 passed, 0 failed |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | clean |
| `cargo fmt --all -- --check` | clean |
| `cargo deny check` | advisories, bans, licenses and sources all pass (exit 0) |
| `cargo audit` | exit 0, 339 locked crates, 1689 advisories, no vulnerabilities |

The license question from the first snapshot was resolved in the concurrent
WASI work (`deny.toml` now allows the WASI runtime licenses), so `cargo deny
check` passes.

## Residual risks and open items

- M-1 is fixed; the remaining race between validating the cache root and using
  it is bounded by the process-lifetime validation and recorded above.
- L-1 to L-5 are fixed with tests; none was a bypass of a stated control.
- Native plugins remain trusted and unsandboxed by decision; the WASI backend
  that appeared during this review was out of scope.
- Same-user attackers are out of scope for the state directory (they can
  rewrite approvals, policies and caches).
- No independent external audit exists.

## Owner decisions requested

1. ~~Fix or accept M-1 (shared temporary cache root).~~ Fixed in this cycle.
2. ~~Decide the license policy for the new WASI runtime dependencies
   (Unicode-3.0 and Zlib).~~ Resolved by the concurrent WASI work; `cargo deny`
   passes.
3. Confirm acceptance of trusted/unsandboxed native plugins and of MCP clients
   being able to dispatch any installed trusted plugin.
