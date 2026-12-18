# TypeScript multi-module fixture

Original fixture authored for UNIVERSAL. It exercises multiple source files,
relative type imports, interfaces, an enum, typed functions, a class-free module
graph and supported control flow (`if`, `for ... of`, local assignment).

- `specs/python.toml` converts to a Python dataclasses package.
- `specs/rust.toml` converts to a Rust module tree.

Expected behavior: both conversions succeed. The test suite imports and executes
the generated Python package and compiles the generated Rust library with
`rustc`.
