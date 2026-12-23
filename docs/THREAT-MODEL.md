# Threat model and security review record

Status: working document maintained by the UNIVERSAL security lane. It records
what is enforced, what is tested, and what is accepted residual risk. It is not
an independent review; the independent review required by Phase M is still
open. The Evidence column names the automated test or document that supports
the claim, and `open` means no test or decision exists yet.

## Assets

- The user's source tree and any directory reachable by the user account.
- Published output, backups and the transaction journals beside them.
- MCP job records, approvals, plugin bundles and caches in the user state
  directory and the temporary directory.
- The integrity of generated output (a plugin must not be able to inject
  files outside the selected output root or silently downgrade a finding).
- Secrets in the host environment.

## Trust boundaries

- **Plugin bundle → host.** Installed executables are untrusted code. Their
  stdout is untrusted data. Native plugins run as the invoking user; see the
  sandboxing decision below.
- **Source project → frontends/backends.** Source files and manifests are
  untrusted input and must never be able to write outside the output root.
- **Plugin responses → host policy.** Dependency mappings, validator findings
  and generated files are validated by the host. Publication policy is the
  host's.
- **MCP client → local state.** An MCP client is not a local user and may not
  approve destructive actions.
- **Transaction journal → filesystem operations.** A journal is data found on
  disk; recovery must not blindly delete or rename paths it names.

## Threats and controls

| Threat | Mitigation | Evidence | Status |
|---|---|---|---|
| Overwriting an existing output directory | New-directory strategy refuses existing destinations; staged publish | `apps/universal-cli/tests/adversarial.rs::existing_output_directory_is_never_overwritten` | mitigated |
| Output through a symlinked destination | Existing/linked destination refused | `adversarial.rs` (Unix), `junctioned_output_destination_is_refused` (Windows) | mitigated |
| Symlinked/junctioned source leaking outside files | Linked content never reaches output | `adversarial.rs` (Unix and Windows junction tests) | mitigated |
| Path traversal in plugin manifests and generated output | Relative-path validation, host-side output contract | `universal-plugin-api` unit tests, `universal-plugin-runtime/tests/runtime.rs::rejects_tampered_manifests`, `plugin_runtime.rs::backend_plugin_output_is_validated_before_publication`, `adversarial.rs::plugin_commands_reject_ids_and_manifests_that_escape_the_store` | mitigated |
| Windows device names, alternate data streams, trailing dots/spaces | Rejected by the plugin path contract | `universal-plugin-api` unit test `rejects_windows_device_names_rewritten_segments_and_separator_collisions` | mitigated |
| Case-insensitive/separator path collisions | Collision key normalizes separators and uppercases; duplicate keys rejected | Same unit test; collision backend in `plugin_runtime.rs` | mitigated |
| Symlinks/junctions inside plugin bundles or store | Bundle walk rejects reparse points; store removal canonicalizes and refuses outside roots | `runtime.rs::rejects_symlinked_bundle_contents_and_entrypoints` (Unix), `rejects_junctions_in_bundles_and_refuses_to_remove_outside_directories` (Windows) | mitigated |
| TOCTOU between bundle inspection and install | Files are copied, the staged copy is re-fingerprinted against the source, then renamed atomically | `runtime.rs` install tests; residual race noted below | partially mitigated |
| Malicious archives / decompression bombs | Plugins are directories, not archives; no decompression is performed; bundle is capped at 64 MiB / 4096 files | `runtime.rs`, `docs/PLUGINS.md` | mitigated |
| Malformed or oversized plugin manifest | Strict `deny_unknown_fields` parse, 64 KiB cap, identity/kind/permission validation | `runtime.rs::rejects_tampered_manifests`, `adversarial.rs` oversized manifest | mitigated |
| Oversized input / unbounded plugin output | 1 MiB request and response lines; the reader caps its buffer before allocating an unbounded line; writer is bounded by a deadline | `runtime.rs::rejects_unbounded_output_without_buffering_it_all`, `rejects_oversized_requests_before_writing_them`, `adversarial.rs::malformed_and_oversized_spec_is_rejected_without_output` | mitigated |
| Malformed semantic IR from a frontend | Strict deserialization, structural validation, span/source checks | `plugin_runtime.rs::frontend_plugin_ir_is_validated_before_backend_generation`; IR property tests | mitigated |
| Plugin protocol abuse (wrong IDs, malformed JSON, invalid UTF-8, missing result, EOF) | Host validates framing; a desynchronized stream is terminated; request IDs must match | `runtime.rs::rejects_malformed_json_and_missing_results_and_terminates_the_plugin`, `rejects_invalid_utf8_output`, `ignores_unrelated_response_ids_before_the_matching_response` | mitigated |
| Plugin timeout / unresponsive plugin | Per-request deadline covers write and response; child is killed | `runtime.rs::enforces_request_timeout_and_terminates_the_plugin`, `times_out_when_a_plugin_stops_reading_requests` | mitigated |
| Environment/secret leakage to plugins | Cleared environment plus a minimal platform allowlist | `runtime.rs::clears_the_environment_and_uses_a_disposable_empty_sandbox` | mitigated |
| Plugin reading host files or spawning processes | **Not mitigated for native plugins**: process isolation only, same user, no OS sandbox | Sandboxing decision below | accepted risk (trusted plugins only) |
| Workspace-boundary bypass through CLI paths | Plugin IDs validated, store paths canonicalized, journal paths must be siblings, MCP output-root confinement | `adversarial.rs`, `transactions.rs` tests, `mcp_client.rs` | partially mitigated |
| MCP self-approval of destructive actions | Approval requires an interactive local terminal; MCP never receives the token | `apps/universal-cli/tests/mcp_jobs.rs::approval_challenge_cannot_be_granted_through_mcp_or_piped_cli_confirmation` | mitigated |
| Approval replay / expiry / action binding | One-time `.consumed` marker, expiry timestamp, action and exact-target comparison | `adversarial.rs::approval_challenges_are_action_bound_expiring_and_consumed_once` (expiry, target mismatch, ungranted, replay), `apps/universal-cli/src/main.rs` unit test (replay after restore rejected), `mcp_jobs.rs` (client cannot approve) | mitigated (same-user state rewrite is out of scope) |
| Concurrent job / conversion races | Atomic staging rename means one publisher wins; loser cleans staging | `adversarial.rs::concurrent_conversions_to_the_same_output_never_publish_partial_results`; MCP job races | partially tested |
| Persistent job database tampering | Workspace-scoped records, validated IDs, raw spec not persisted, interrupted jobs recovered instead of trusted | `apps/universal-cli/src/main.rs` job persistence unit tests, `mcp_jobs.rs`; no black-box MCP tampering test | partially mitigated |
| Transaction journal tampering | Journal name/ID must match, schema and size checked, paths must be private siblings and distinct, recovery refuses reparse points before deleting/renaming, and phase writes replace the journal atomically (a swapped symlink is replaced, never followed) | `universal-application` transactions tests (`rejects_tampered_journal_metadata`, `recovery_refuses_symlinked_staging_directories`, `recovery_refuses_junction_staging_directories`, `rejects_journals_that_reference_paths_outside_their_directory`, `phase_writes_replace_a_swapped_journal_symlink_instead_of_following_it`) | mitigated (residual TOCTOU) |
| Cache poisoning / staleness | Cached plans are compared with the freshly computed deterministic plan; mismatches are reported and replaced; plan IDs include source/spec/plugin fingerprints. Persistent module-output entries are schema-gated and every key, IR digest, per-file digest and payload digest is re-verified before reuse; corrupt entries are deleted | `adversarial.rs::tampered_plan_cache_is_invalidated_and_repaired`, `module_conversion.rs::corrupted_output_cache_entries_are_never_reused` | mitigated |
| Child-process cleanup | `shutdown` and `Drop` kill and wait; worker threads are joined; sandbox directory removed | `runtime.rs` timeout tests, sandbox test | mitigated |
| Generated source execution boundaries | Generated code is only executed by explicit fixed-command checks behind `--allow-execution` and typed confirmation | `docs/SUPPORTED-MATRIX.md`, CLI tests | mitigated (by policy) |
| Dependency resolver package confusion | Host rejects unknown sources, duplicates, mismatched ecosystems, invalid package identities and versions; provenance is host-assigned | `universal-application` resolver tests, `plugin_runtime.rs` resolver tests | mitigated |
| Validator path spoofing / diagnostic downgrade | Paths must be in the staged set; error severity blocks even when the plugin clears the flag | `universal-application` validator tests, `plugin_runtime.rs` escape/downgrade cases | mitigated |
| Supply-chain substitution | `cargo deny`/`cargo audit`; plugin bundle SHA-256 fingerprint detects file substitution; optional `.trust.json` pins allowed digests and refuses unpinned installs; optional Ed25519 publisher signatures are verified whenever present and enforced by the trust policy; post-install `verify_installed` re-checks | `runtime.rs::installed_bundle_digest_detects_substitution_and_staging_is_not_discovered`, `trust_policy_pins_bundle_digests_and_refuses_unknown_plugins`, `valid_signature_is_accepted_at_install_and_at_load`; digest surfaced in plugin records and conversion provenance | partially mitigated (publisher identity only when the policy lists trusted keys) |
| Plugin upgrade/rollback history redirected outside the store | Version history is a hidden store directory; symlinks/junctions at `.versions` or per-plugin history are refused before any rename; retained entries must be real directories | `runtime.rs::version_history_junctions_are_refused_and_never_redirect_retention` (Windows), `retains_replaced_bundles_and_rolls_back_and_forward` | mitigated |
| Case-folded output collision (Windows) | Existing destination is checked through the case-insensitive filesystem, so a differently cased path is refused | `adversarial.rs::case_folded_existing_output_is_never_overwritten` (Windows) | mitigated |
| Plugin signature forgery or publisher key substitution | Ed25519 `verify_strict` over a domain-separated signing digest; `key_id` must equal SHA-256 of the embedded public key (checked at manifest validation and at trust-policy parse); a signature is always verified when present, even with no policy; trusted keys and per-plugin key restrictions come from the policy; checked at install, load and rollback | `universal-plugin-runtime/tests/runtime.rs` signature tests (`valid_signature_is_accepted_at_install_and_at_load`, `tampered_signed_bundle_is_rejected_at_install_and_at_load`, `signature_from_an_untrusted_key_is_rejected_even_when_the_digest_is_pinned`), `adversarial.rs::forged_or_untrusted_signatures_are_never_accepted` | mitigated |
| Digest confused with a signature (or the reverse) | Pinning and signature verification are independent: a matching digest never exempts a bundle from signature checks, and a valid signature never exempts it from a pinned digest | `runtime.rs::signature_from_an_untrusted_key_is_rejected_even_when_the_digest_is_pinned`, `adversarial.rs::plugin_trust_policy_pins_digests_and_blocks_substituted_bundles` | mitigated |
| Redirected or malformed plugin trust policy | Policy must be a regular file (symlinks, junctions and directories refused; a dangling link is an error, not an absent policy), strict JSON schema with unknown fields rejected, trusted key ids must hash their public key, `require_signatures` without keys is refused, and a non-empty `trusted_keys` list requires a valid signature by a listed key; a malformed policy makes every plugin command fail closed | `adversarial.rs::malformed_or_redirected_trust_policies_fail_closed`, `runtime.rs::trust_policy_pins_bundle_digests_and_refuses_unknown_plugins`, `dangling_trust_policy_link_fails_closed`, `trusted_keys_without_require_signatures_still_require_a_signature` | mitigated |
| Persistent output-cache poisoning | Every entry re-verifies its key, relative path, IR digest, per-file content digests, payload digest and generated-path safety before reuse; corrupt entries are deleted and regenerated; per-file keys are dependency-aware; the shared cache root is used only when it is a real directory private to the current user (a hostile pre-created path bypasses every persistent cache) and schema metadata is written through `create_new` + rename, never followed | `adversarial.rs::persistent_output_cache_is_verified_before_reuse`, `forged_cache_entries_with_traversal_paths_are_discarded`, `pre_created_shared_cache_directory_is_never_trusted`; `module_conversion.rs` unit tests `corrupted_module_file_cache_entries_are_never_reused`, `corrupted_output_cache_entries_are_never_reused`; `universal-application` unit tests `shared_cache_directory_must_be_private_and_unlinked`, `cache_metadata_writes_never_follow_a_planted_link` | mitigated |
| Stale cache reuse across configurations, plugins or toolchains | Keys bind schema version, compiler/IR/plugin-API environment, project name, output strategy, IR schema/version, target role and configuration, and every plugin's id/version/bundle digest; source and IR digests are bound per target or per file | `adversarial.rs::per_file_cache_invalidates_dependents_only` (unchanged module hit, dependent invalidated), `persistent_output_cache_is_verified_before_reuse` (renamed project misses); `module_conversion.rs::per_file_cache_invalidates_changed_module_and_dependents_only` | mitigated |
| MCP plugin selector smuggling, workspace escape or approval bypass | Selector ids are only looked up in the installed plugin set with the expected kind (never joined to a path), dispatch re-discovers under the trust policy, and a conversion job has no approval authority; workspace confinement is unchanged | `adversarial.rs::mcp_plugin_dispatch_rejects_wrong_kinds_and_path_like_ids`, `mcp_jobs.rs` selector tests, `adversarial.rs::approval_challenges_are_action_bound_expiring_and_consumed_once` | mitigated |
| Java frontend on hostile input (deep nesting, oversized file, invalid UTF-8, panic) | Iterative syntax-depth guard at 200 levels before lowering, 2 MiB per-source cap, 500 000-file cap, checked numeric parsing, refusals publish no output and are reported as preflight errors (exit 4), not internal errors | `adversarial.rs::deeply_nested_and_oversized_java_sources_are_refused_without_output` | mitigated |
| SBOM/attestation input injection from a malicious lockfile | Lockfile parsed as TOML; all package-derived strings are emitted through `serde_json` (escaped), purl components are percent-encoded per the purl specification, the root is the workspace package identified by name, version and absence of a `source` (duplicates refused), checksums must be 64 hex characters, and the serial number is deterministic; the SBOM is attested together with the binary it was produced from | `apps/universal-cli/tests/sbom.rs`, `adversarial.rs::sbom_output_is_deterministic_with_a_stable_serial_number`, `main.rs` unit tests `sbom_purl_components_are_percent_encoded`, `sbom_root_is_the_workspace_package_not_a_name_version_duplicate` | mitigated |

## Plugin sandboxing decision (Phase F)

Native dynamic plugins are **TRUSTED / UNSANDBOXED**. The runtime provides
process isolation, a cleared environment, an empty working directory, bounded
messages and deadlines. It does **not** provide an OS sandbox: the child runs
with the user's filesystem, network and process rights. Manifests may only
declare `filesystem = "none"` and no network/process permissions, but for a
native executable those fields are declarations validated by the host, not
enforced restrictions. Do not describe native plugins as sandboxed.

A WASI/WASM route is now **implemented** for untrusted plugins:

- A `.wasm` bundle entrypoint runs in-process under `wasmtime` (36 LTS) with
  `wasmtime-wasi` (preview1). The guest receives exactly one bounded JSON
  request on stdin, writes to a bounded stdout pipe and has stderr discarded.
  Only its own bundle directory is preopened (read-only) at guest `/`; the
  environment and argument list are empty; TCP/UDP and name lookup are
  disabled and no process-spawning host function is exposed. Fuel,
  linear-memory and wall-clock limits are enforced (defaults 10^10 fuel,
  256 MiB and 30 s). The trust level is reported as SANDBOXED only on this
  path, and the tests prove directory escapes, writes and process spawns are
  refused.
- Native executable plugins remain the default and are TRUSTED/UNSANDBOXED:
  process isolation with a cleared environment, an empty working directory,
  bounded messages and deadlines, but no OS-level sandbox. Manifests may only
  declare `filesystem = "none"` and no network/process permissions, but for a
  native executable those are host-validated declarations, not enforced
  restrictions. Do not describe native plugins as sandboxed.
- Licenses: the wasmtime tree additionally requires Unicode-3.0 and Zlib,
  both OSI-approved permissive licenses. This was approved explicitly in
  ADR 0006 and added to `deny.toml`; `cargo deny` and `cargo audit` are clean.

Risk decision: native, explicitly installed plugins remain the default runtime
and are trusted code; owner acceptance is required for that residual risk.
Mitigations that do apply: install/remove require typed confirmations, bundles
are validated and capped, optional digest pinning and Ed25519 signatures
enforce reviewed bundle identities, the environment is cleared, protocol
messages are bounded, and every path/value returned by a plugin is
re-validated by the host. Untrusted third-party plugins should be shipped as
`.wasm` bundles so the WASI limits and confinement apply.

## Fresh-eyes review (Wave 4)

A new reviewer pass covered: the four `unsafe` functions in
`apps/universal-cli/src/main.rs` (read-only), the plugin process boundary, the
transaction journal, path handling, and MCP authorization/approval code
(read-only; `main.rs` is outside this bundle).

Findings and disposition:

1. **Medium - journal write followed a swapped path.** `TransactionJournal::write`
   truncated `self.path` in place, so a symlink placed at the journal path between
   phases would redirect the write outside the transaction directory. Fixed:
   each phase is written to a private `create_new` temp file and renamed over the
   journal, which replaces a symlink instead of following it. Evidence:
   `phase_writes_replace_a_swapped_journal_symlink_instead_of_following_it`.
   Residual: rename-based replacement is atomic per phase, but a racing writer
   with write access to the output parent can still deny service.
2. **Medium - plugin version history could be redirected.** The retained-bundle
   history used `create_dir_all` and `read_dir` without checking for reparse
   points, so a junction at `.versions/<id>` could move bundles outside the store
   or feed attacker content into rollback. Fixed: the history root and each
   plugin history directory must be real directories, and rollback refuses a
   linked current install. Evidence: Windows
   `version_history_junctions_are_refused_and_never_redirect_retention`.
   Residual: same-user TOCTOU between the check and the rename.
3. **Low - no enforced bundle identity.** Install accepted any well-formed
   bundle. Addressed with the optional digest-pinning policy; with no policy the
   behaviour is unchanged and remains a documented residual risk.
4. **Low - case-folded destination.** NTFS treats `OUT` and `out` as the same
   directory; the existing-destination check already refuses through the
   filesystem. Added a Windows regression test rather than a code change.
5. **Informational - MCP approvals.** Reviewed `create_approval_challenge`,
   `consume_approval_challenge`, `validate_approval_challenge` and
   `approve_challenge_from_cli`: expiry (`expires_at_unix_ms`), action and exact
   target binding, one-time `create_new` consumed marker, and the interactive
   terminal requirement are all present. Added a black-box MCP test covering
   target mismatch, expiry, ungranted use and replay:
   `adversarial.rs::approval_challenges_are_action_bound_expiring_and_consumed_once`.
   Residual: the approval gate trusts the per-user private approvals directory; a
   same-user attacker who can rewrite it can also approve directly.

No critical or high issue was found in the reviewed areas. The review is
independent of the original implementation but is not an external audit.

## Fresh-eyes review (2026-12-23): newest surfaces

Full report: [`SECURITY-REVIEW-2026-12-23.md`](SECURITY-REVIEW-2026-12-23.md). Scope:
plugin bundle signing and trust-policy parsing, the persistent per-file output cache, MCP plugin
dispatch, the Java source frontend, and SBOM/attestation inputs. Method: read-only code review,
manual probes, and nine new black-box tests in `apps/universal-cli/tests/adversarial.rs`.

Findings (remediated 2026-12-23; see the review for test evidence):

1. **Medium (fixed) - shared temporary directory is trusted for cache state.** The plan, module
   output and per-file caches live under `std::env::temp_dir()/.universal-cache`
   (`universal-application/src/lib.rs` `persistent_cache_root`; `module_conversion.rs`
   `module_output_disk_root`). The root is now used only when it is a real directory (no symlink
   or junction), private to the user (Unix 0700 enforced and verified; Windows canonical identity)
   and writable by this process; otherwise every persistent cache level is bypassed. Schema
   metadata is written through `create_new` + rename, so a planted `schema.json` symlink is
   replaced, never followed. Tests: `adversarial.rs::pre_created_shared_cache_directory_is_never_trusted`,
   `universal-application` `shared_cache_directory_must_be_private_and_unlinked`,
   `cache_metadata_writes_never_follow_a_planted_link`.
2. **Low (fixed) - SBOM purl is not encoded.** `cargo_purl` percent-encodes each component
   (`purl_encode_segment`); test `sbom_purl_components_are_percent_encoded`.
3. **Low (fixed) - SBOM root selection.** The root now requires name, version and the absence of a
   lockfile `source`, and duplicate matches are refused; test
   `sbom_root_is_the_workspace_package_not_a_name_version_duplicate`.
4. **Low (fixed) - oversized source reports an internal error.** `ApplicationError::Project` now
   maps to exit `4` (preflight) in conversion; the Java adversarial test asserts it.
5. **Low (fixed) - a dangling trust-policy link silently disables the policy.**
   `PluginStore::open` uses `symlink_metadata`: only a truly absent policy is permissive; a
   dangling link fails closed. Test `runtime.rs::dangling_trust_policy_link_fails_closed`.
6. **Low (fixed) - trusted keys without `require_signatures`.** A non-empty `trusted_keys` list is
   now itself a signature requirement. Test
   `runtime.rs::trusted_keys_without_require_signatures_still_require_a_signature`.
7. **Informational - load-to-spawn TOCTOU.** The bundle is verified at discovery but the
   executable is spawned later by path; a same-user attacker can replace it in between.
8. **Informational - one tampered plugin blocks all discovery.** `discover` returns the first
   error, so a single corrupted installed bundle disables every plugin command until removed.
9. **Informational - MCP plugin selectors share the user's trust.** Any MCP client can dispatch
   any installed, trusted plugin; there is no per-plugin MCP allowlist. This is consistent with
   the trusted/unsandboxed plugin decision but should be part of the acceptance.

Verified sound in the reviewed code: strict signature field parsing, key-id binding, domain
separation, signature-always-verified, pin/signature independence, policy file type checks,
cache entry re-validation and dependency-aware per-file keys, MCP selector validation, Java depth
and size bounds, and serde-based SBOM construction. `cargo audit` is clean at this snapshot
(339 crates). `cargo deny check licenses` initially flagged Zlib (`foldhash`) and Unicode-3.0
(`icu_*`) from the new wasmtime/WASI dependencies; both are OSI-approved permissive licenses and
were explicitly approved in ADR 0006 and added to `deny.toml`, so the check is now clean.

This is an internal review by an agent working inside the repository, not an independent
external audit.


## `unsafe` review (read-only)

The workspace lint denies `unsafe_code`; the only first-party exceptions are
four functions in `apps/universal-cli/src/main.rs`, each carrying
`#[allow(unsafe_code)]`. They were reviewed by reading the code; this is not an
independent review.

1. `terminate_process_group` (Unix): calls `kill(-pid, SIGKILL)` after rejecting
   `0` and values above `i32::MAX`; the child was spawned as its own process
   group, so the negated PID targets only that group. Finding: sound; the
   group-kill is the intended way to stop a timed-out process tree.
2. `process_is_alive` (Unix): calls `kill(pid, 0)` after rejecting `0` and
   values above `i32::MAX`. Signal 0 delivers nothing. Permission denied is
   treated as alive. Finding: sound; PID reuse can report a recycled process as
   alive, which is inherent to the API and only affects liveness hints.
3. `process_is_alive` (Windows): `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION,
   0, pid)`; a null handle is handled, `GetExitCodeProcess` is checked and
   `CloseHandle` is always called exactly once. Finding: no handle leak and no
   unchecked API result; the same PID-reuse caveat applies.
4. `replace_private_file` (Windows): `MoveFileExW` with NUL-terminated
   UTF-16 buffers that outlive the call, `MOVEFILE_REPLACE_EXISTING |
   MOVEFILE_WRITE_THROUGH`, and the return value checked with
   `last_os_error` on failure. Finding: pointer validity is proven by the
   owning `Vec`s; the destination is private state written through validated
   names. Residual: the Win32 call follows reparse points in the destination
   parent, which is inside the user state directory.

## Residual risks and open work

- Native plugin code is not sandboxed (owner acceptance required); untrusted
  plugins should be shipped as `.wasm` bundles, which run under the WASI
  sandbox with enforced limits and confinement.
- Cache state (plan, module output, per-file) now validates the shared
  temporary-directory root before use: a hostile pre-created path (link,
  non-directory, foreign owner, non-private mode) disables every persistent
  cache level instead of being trusted, and schema metadata is written through
  `create_new` + rename. Residual: a racing attacker who can swap the directory
  between validation and a later write is not fully excluded without
  handle-relative cache I/O; same-user attackers remain out of scope.
- Install-time TOCTOU cannot be eliminated portably with path-based APIs; the
  staged copy is re-fingerprinted but a racing writer can still change the
  source after the comparison. Handle-based file APIs are the next step.
- Load-to-spawn TOCTOU: a bundle is signature-verified at discovery but its
  executable is spawned later by path, so a same-user attacker can replace it
  in between.
- Recovery has a TOCTOU window between `symlink_metadata` and
  `remove_dir_all`/`rename`; recovery requires an explicit typed confirmation.
  The same window remains for the version-history and journal checks.
- Approval replay/expiry/action binding are covered black-box; persistent
  job-database tampering and MCP job races still lack dedicated adversarial
  tests. Cross-process cache reuse/corruption and dependent invalidation now
  have CLI-level adversarial tests.
- Bundle digests are integrity metadata; Ed25519 signatures are supported and
  always verified when present, but publisher identity is only enforced when
  the trust policy lists trusted keys. The default policy is permissive.
- The plugin trust policy is opt-in: a store without `.trust.json` accepts any
  well-formed bundle, so operator discipline is part of the control. When it
  exists, a non-empty `trusted_keys` list now requires a valid signature by a
  listed key, and a dangling or unreadable policy fails closed.
- `cargo audit` is clean at the 2026-12-23 snapshot (339 crates); `cargo deny
  check` passes after the WASI runtime license decision.
- No independent security review has been completed; the Wave 4 and 2026-12-23
  fresh-eyes passes are internal reviews.

## Security response policy

See [`SECURITY.md`](../SECURITY.md) for vulnerability reporting instructions.
Reports are triaged by severity; critical/high findings block a release claim
until fixed or explicitly accepted by the owner with a recorded mitigation.
