# Python multi-package fixture

Original fixture authored for UNIVERSAL. It exercises a package with multiple
modules, relative imports, a dataclass, an enum with `auto()`, typed functions,
a list parameter and supported control flow.

`specs/rust.toml` converts the documented Python subset to a Rust module tree.

Expected behavior: conversion succeeds and the generated Rust library compiles
with `rustc`.
