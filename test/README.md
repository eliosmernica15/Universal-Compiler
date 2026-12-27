# Universal conversion test project

A deliberately small mixed-language fixture used to exercise the compiler
end to end. Nothing here is a production app; each language folder contains
the same tiny shop/cart logic (`add`, `total`, `greet`, `classify`, plus a
TypeScript cart interface) written inside that frontend's documented subset,
so conversions are comparable across languages.

## Layout

```
test/
  website/                 static page (index.html, styles.css, untyped app.js)
  src/
    typescript/cart.ts     TypeScript module frontend
    javascript/pricing.js  JSDoc-typed JavaScript frontend
    python/inventory.py    Python frontend
    go/pricing.go          Go frontend
    java/Money.java        Java frontend
    rust/cart.rs           Rust frontend
    c/calc.c, c/legacy.c   C frontend
    csharp/ cpp/ kotlin/ swift/       identified-only languages (no frontend)
  specs/                   v1 module specs (python.toml, rust.toml, go.toml)
                           and a v2 fanout spec (fanout-v2.toml)
  out/                     generated conversion outputs and logs (git-ignored)
```

## Reproduce

Build the CLI once, then run inventory, the compatibility matrix, the
single-language conversions, and the combined conversions:

```powershell
cargo build -p universal-cli --bin universal --locked
$exe = '.\target\debug\universal.exe'

# Inventory + N x M matrix (sources x targets python,rust,go)
& $exe inventory test/src
& $exe compatibility --inventory test/src --sources typescript,javascript,python,go,java,rust,c --targets python,rust,go

# Single language -> single target (spec form, one frontend at a time)
& $exe convert test/src/typescript --spec test/specs/python.toml --source-language typescript --output test/out/single/typescript-to-python --json
# ... repeat for javascript/python/go/java/rust/c x python/rust/go

# Combined mixed-language project -> one target, and -> all three targets
& $exe convert test/src --target python --sources typescript,javascript,python,go,java,rust,c --output test/out/combined-to-python --json
& $exe convert test/src --target rust   --sources typescript,javascript,python,go,java,rust,c --output test/out/combined-to-rust --json
& $exe convert test/src --target go     --sources typescript,javascript,python,go,java,rust,c --output test/out/combined-to-go --json
& $exe convert test/src --target python --target rust --target go --sources typescript,javascript,python,go,java,rust,c --output test/out/combined-fanout-all --json
```

Conversion destinations must not already exist; delete `test/out/<case>`
before re-running a case.

## Verified results (Windows, Rust 1.99.1)

- Inventory: 11 files in `src/` (6 supported languages, 5 identified-only),
  0 diagnostics. `website/` inventories as HTML/CSS identified-only plus
  JavaScript PARTIAL with 0 convertible files by default.
- Single-language spec conversions: **21/21 pass**
  (typescript, javascript, python, go, java, rust, c) x (python, rust, go);
  the C matrix passes through the new bounded C frontend.
- Combined mixed project (all seven languages):
  - to Python: pass, 6 language groups published as bounded subprojects
  - to Rust: pass, 7 groups
  - to Go: pass, 7 groups
  - fan-out to Python+Rust+Go in one operation: pass, 7 groups per target
- Website folder: conversion is refused (no convertible files by default;
  explicitly selecting `javascript` is refused because the untyped DOM
  script produces no declarations). Static HTML/CSS are identified only.
- Generated Python from the combined run passes `python -m py_compile`.

Mixed conversion preserves per-language subprojects and boundaries; it does
not merge cross-language calls into one unified application. Identified-only
languages (C++, C#, Kotlin, Swift) are inventoried but have no semantic
frontend, so they are never silently converted.

## Bugs found by this fixture and fixed

1. **Go nested sources**: mixed Go sources below their group directory
   (`go/pricing.go`) were rejected by the flat-package Go mapper. The mapper
   now uses the basename stem (duplicate stems still refuse).
2. **JavaScript silently dropped in mixed mode**: inventory marks JS as
   PARTIAL, so selection excluded it even when explicitly requested. Explicit
   language selection now includes PARTIAL-frontend files and lets the
   frontend convert typed JSDoc or refuse untyped input. The registry JS IR
   is relabelled `javascript`, and Project IR span-bounds checks exempt only
   the documented `javascript-jsdoc-v1` normalized-span profile.
3. **Python -> Python blocked**: the pair had no behavior evidence. Added
   `behavior.rs::python_to_python_preserves_behavior` (generated Python
   executed against the original) and promoted the pair in the compatibility
   matrix, so mixed projects containing Python sources can target Python.
4. **C frontend (new language)**: bounded C subset (c_frontend.rs) compiles
   to Python/Rust/Go. Its first or-loop lowering discarded the i++
   update (IR loop updates are pure expressions), hanging generated loops;
   or now lowers to initializer + while with the update appended to
   the body, and continue in such a loop is refused.

5. **Empty-IR fail-open**: sources lowering to zero declarations (e.g. an
   untyped DOM script) published an empty package as success. Conversion now
   refuses with `frontend produced no declarations ...` and publishes nothing.
