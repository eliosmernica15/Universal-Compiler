# Inventory acceptance fixture

One repository containing TypeScript, Python, Go and Java (plus Kotlin,
JavaScript, Rust, C and Ruby), nested projects, generated output, vendored
sources, Unicode and spaced paths, a malformed manifest, an ignored secret and
an unsupported language.

`Cargo.toml` files are deliberately absent: `tests/inventory.rs` copies this
tree to a temporary directory and generates a Cargo workspace there, so the
workspace build never sees a nested Cargo package.

This tree is read-only input; the test never modifies it.
