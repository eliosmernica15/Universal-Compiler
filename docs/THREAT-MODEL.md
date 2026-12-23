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
| Supply-chain substitution | `cargo deny`/`cargo audit`; plugin bundle SHA-256 fingerprint detects file substitution; optional `.trust.json` pins allowed digests and refuses unpinned installs; post-install `verify_installed` re-checks | `runtime.rs::installed_bundle_digest_detects_substitution_and_staging_is_not_discovered`, `trust_policy_pins_bundle_digests_and_refuses_unknown_plugins`; digest surfaced in plugin records and conversion provenance | partially mitigated (no publisher signature) |
| Plugin upgrade/rollback history redirected outside the store | Version history is a hidden store directory; symlinks/junctions at `.versions` or per-plugin history are refused before any rename; retained entries must be real directories | `runtime.rs::version_history_junctions_are_refused_and_never_redirect_retention` (Windows), `retains_replaced_bundles_and_rolls_back_and_forward` | mitigated |
| Case-folded output collision (Windows) | Existing destination is checked through the case-insensitive filesystem, so a differently cased path is refused | `adversarial.rs::case_folded_existing_output_is_never_overwritten` (Windows) | mitigated |

## Plugin sandboxing decision (Phase F)

Native dynamic plugins are **TRUSTED / UNSANDBOXED**. The runtime provides
process isolation, a cleared environment, an empty working directory, bounded
messages and deadlines. It does **not** provide an OS sandbox: the child runs
with the user's filesystem, network and process rights. Manifests may only
declare `filesystem = "none"` and no network/process permissions, but for a
native executable those fields are declarations validated by the host, not
enforced restrictions. Do not describe native plugins as sandboxed.

A WASI/WASM route was evaluated but is **deferred** in this bundle:

- Wasmtime is the natural Rust-embedded runtime, but it is not a workspace
  dependency and `Cargo.toml` is outside this bundle's ownership. Exact
  request: `wasmtime` and `wasmtime-wasi` (both Apache-2.0 WITH
  LLVM-exception; Cranelift is pulled in), pinned to the current stable major
  at implementation time. This bundle cannot add dependencies, so no version
  was resolved here; the version must be chosen and license-checked
  (`cargo deny`) when the owner approves the change.
- A WASI plugin model needs a new bundle format (`.wasm` entrypoint), a new
  manifest discriminator, host functions for the JSON protocol, fuel/epoch
  limits and preopened directory policy. None of that can be added without
  changing `Cargo.toml` and the CLI dispatch in `apps/universal-cli/src/main.rs`.
- Without OS-enforced proof (WASI or a platform sandbox) the honest claim is
  process isolation only, which is what the product and docs say.

Risk decision: trusted, explicitly installed native plugins remain the only
runtime option. Owner acceptance is required for this residual risk. Mitigations
that do apply: install/remove require typed confirmations, bundles are validated
and capped, optional digest pinning enforces reviewed bundle identities, the
environment is cleared, protocol messages are bounded, and every path/value
returned by a plugin is re-validated by the host.

Concrete WASI implementation request (not started): add `wasmtime` and
`wasmtime-wasi` (Apache-2.0 WITH LLVM-exception) at the current stable major,
introduce a `.wasm` bundle discriminator in `plugin.json`, run the JSON protocol
over WASI stdio with no inherited directories, no network, no process spawning,
and fuel/epoch plus memory limits. This changes `Cargo.toml`,
`universal-plugin-runtime` and the CLI dispatch; only the documentation and risk
decision are in this bundle.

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

- Native plugin code is not sandboxed (owner acceptance required).
- Install-time TOCTOU cannot be eliminated portably with path-based APIs; the
  staged copy is re-fingerprinted but a racing writer can still change the
  source after the comparison. Handle-based file APIs are the next step.
- Recovery has a TOCTOU window between `symlink_metadata` and
  `remove_dir_all`/`rename`; recovery requires an explicit typed confirmation.
  The same window remains for the version-history and journal checks.
- Approval replay/expiry/action binding are now covered black-box, but
  persistent job-database tampering, MCP job races and cache staleness across
  processes still lack dedicated adversarial tests.
- Bundle digests are integrity metadata, not signatures. Digest pinning now
  enforces a reviewed identity when `.trust.json` exists, but no publisher
  identity is verified and the default policy is permissive.
- The plugin trust policy is opt-in: a store without `.trust.json` accepts any
  well-formed bundle, so operator discipline is part of the control.
- No independent security review has been completed; the Wave 4 fresh-eyes pass
  is an internal second review.
- `cargo deny`/`cargo audit` were last clean locally; remote CI has not run.

## Security response policy

See [`SECURITY.md`](../SECURITY.md) for vulnerability reporting instructions.
Reports are triaged by severity; critical/high findings block a release claim
until fixed or explicitly accepted by the owner with a recorded mitigation.
