# Contributing

## Local checks

Use the repository's pinned Rust toolchain and lockfile. Before submitting Rust changes, run:

```powershell
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --workspace --release --locked
cargo deny check
cargo audit
```

The current verified baseline is recorded in `docs/implementation/BUILD_PLAN.md`
(Windows, Rust 1.99.1: 385 tests, 0 failures).

Changes to supported behavior should include focused tests and update the CLI reference,
supported matrix, and relevant safety or format documentation. Keep conversion claims limited
to behavior demonstrated by fixtures and tests.

## Dependency and safety policy

The approved dependency license allowlist is in `deny.toml`; do not expand it without explicit
maintainer approval. Audit direct and transitive dependencies, preserve required notices, and
do not add model downloads, hosted inference, dependency installation, shell execution, or
unconfirmed destructive behavior.

Do not include credentials, private source, or generated build artifacts in changes. For
security issues, follow the private reporting guidance in the repository's
[`SECURITY.md`](../SECURITY.md).
