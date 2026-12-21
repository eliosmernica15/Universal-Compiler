# Fuzz targets

Run on a Unix host with nightly Rust: `cargo install cargo-fuzz && cargo +nightly fuzz run <target>`
(targets: `typescript_frontend`, `python_frontend`, `ir_deserializer`, `spec_toml`).
Not run in this repository's CI or on Windows. Bounded randomized equivalents run in
`cargo test` (`crates/*/tests/*_properties.rs`). Minimize any crash into a regression test.
