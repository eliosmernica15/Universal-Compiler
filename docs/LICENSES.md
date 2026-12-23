# License Policy and Inventory

Allowed dependency licenses are MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause, ISC, 0BSD, and
Apache-2.0 WITH LLVM-exception. [`deny.toml`](../deny.toml) enforces this allowlist and rejects
unknown registry/git sources.

`licenses/third-party.json` records direct dependencies and their declared licenses. The
`universal sbom` command emits a CycloneDX inventory for the locked workspace dependency graph in
the embedded Cargo.lock, including registry archive checksums; it may include target-specific
crates and is not a per-platform binary SBOM. The SBOM does not independently assert third-party
license expressions; CI is configured to run `cargo-deny` against the full resolved dependency graph and
`cargo-audit` against the lockfile (CI has not yet started a job, so these checks are currently local). Each native release artifact is accompanied by this inventory
and a SHA-256 checksum. Tagged releases are configured to generate Sigstore-backed provenance
attestations for release assets and an SBOM attestation for each binary using the MIT-licensed
[`actions/attest` v4](https://github.com/actions/attest/tree/1e69f48acb82d1966a394da916b4c1698aa569d6),
pinned to that commit; none have been published yet.
