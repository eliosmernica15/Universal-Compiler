# Universal conversion test project

A deliberately small mixed-language fixture used to exercise the compiler
end to end. Nothing here is a production app; each language folder contains
the same tiny shop/cart logic (`add`, `total`, `greet`, `classify`, plus a
TypeScript cart interface, a C `calc.c`, a C++ `calc.cpp`, and a C#
`Calc.cs`) written
inside that frontend's documented subset,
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
    cpp/calc.cpp           C++ frontend
    csharp/Calc.cs         C# frontend
    kotlin/ swift/                     identified-only languages (no frontend)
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
& $exe compatibility --inventory test/src --sources typescript,javascript,python,go,java,rust,c,cpp,csharp --targets python,rust,go

# Single language -> single target (spec form, one frontend at a time)
& $exe convert test/src/typescript --spec test/specs/python.toml --source-language typescript --output test/out/single/typescript-to-python --json
# ... repeat for javascript/python/go/java/rust/c/cpp/csharp x python/rust/go

# Combined mixed-language project -> one target, and -> all three targets
& $exe convert test/src --target python --sources typescript,javascript,python,go,java,rust,c,cpp,csharp --output test/out/combined-to-python --json
& $exe convert test/src --target rust   --sources typescript,javascript,python,go,java,rust,c,cpp,csharp --output test/out/combined-to-rust --json
& $exe convert test/src --target go     --sources typescript,javascript,python,go,java,rust,c,cpp,csharp --output test/out/combined-to-go --json
& $exe convert test/src --target python --target rust --target go --sources typescript,javascript,python,go,java,rust,c,cpp,csharp --output test/out/combined-fanout-all --json
```

Conversion destinations must not already exist; delete `test/out/<case>`
before re-running a case.

## Verified results (Windows, Rust 1.99.1)

- Inventory: 12 files in `src/` (9 supported languages, with C contributing
  2 files; 2 identified-only languages), 0 diagnostics, 9 convertible files.
  `website/` inventories as HTML/CSS identified-only plus
  JavaScript PARTIAL with 0 convertible files by default.
- Single-language spec conversions: **27/27 pass**
  (typescript, javascript, python, go, java, rust, c, cpp, csharp) x (python, rust, go);
  the C, C++ and C# matrices pass through their bounded frontends.
- Combined mixed project (all nine languages):
  - to Python: pass, 9 language groups published as bounded subprojects
  - to Rust: pass, 9 groups
  - to Go: pass, 9 groups
  - fan-out to Python+Rust+Go in one operation: pass, 9 groups per target
- Website folder: conversion is refused (no convertible files by default;
  explicitly selecting `javascript` is refused because the untyped DOM
  script produces no declarations). Static HTML/CSS are identified only.
- Generated Python from the combined run passes `python -m py_compile`.

Mixed conversion preserves per-language subprojects and boundaries; it does
not merge cross-language calls into one unified application. Identified-only
languages (Kotlin, Swift) are inventoried but have no semantic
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
6. **C++ frontend (new language)**: bounded C++ subset (`cpp_frontend.rs`)
   compiles to Python/Rust/Go, building on the C frontend with
   `std::string` by value or `const&` and string concatenation. C++
   conditions arrive wrapped in `condition_clause` nodes and reference
   parameters expose their inner declarator as a plain child; both
   shapes are handled, and classes/namespaces/templates refuse.
7. **C# frontend (new language)**: bounded C# subset (`csharp_frontend.rs`)
   compiles to Python/Rust/Go — static classes and methods, `const`
   fields, arrow-bodied methods, qualified and unqualified calls.
   Instance members, namespaces, generics and properties refuse.
