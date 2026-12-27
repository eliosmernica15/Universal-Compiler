# Universal Compiler - conversion test scenarios

This branch contains **only test scenarios**: for each scenario, the input source folder(s), the generated compilation output we actually produced, and a `result.md` recording the command and outcome. It intentionally contains no application code from `main`; the compiler itself lives on `main`.

Folder naming: `<source>-to-<target>` for single-language conversions, `mixed-...` for combined-language conversions.

## Scenarios

| Folder | Conversion | Status |
|---|---|---|
| `typescript-to-python` | typescript -> python | PASS |
| `typescript-to-rust` | typescript -> rust | PASS |
| `typescript-to-go` | typescript -> go | PASS |
| `javascript-to-python` | javascript -> python | PASS |
| `javascript-to-rust` | javascript -> rust | PASS |
| `javascript-to-go` | javascript -> go | PASS |
| `python-to-python` | python -> python | PASS |
| `python-to-rust` | python -> rust | PASS |
| `python-to-go` | python -> go | PASS |
| `go-to-python` | go -> python | PASS |
| `go-to-rust` | go -> rust | PASS |
| `go-to-go` | go -> go | PASS |
| `java-to-python` | java -> python | PASS |
| `java-to-rust` | java -> rust | PASS |
| `java-to-go` | java -> go | PASS |
| `rust-to-python` | rust -> python | PASS |
| `rust-to-rust` | rust -> rust | PASS |
| `rust-to-go` | rust -> go | PASS |
| `c-to-python` | c -> python | PASS |
| `c-to-rust` | c -> rust | PASS |
| `c-to-go` | c -> go | PASS |
| `cpp-to-python` | cpp -> python | PASS |
| `cpp-to-rust` | cpp -> rust | PASS |
| `cpp-to-go` | cpp -> go | PASS |
| `mixed-all-to-python` | mixed -> python | PASS |
| `mixed-all-to-rust` | mixed -> rust | PASS |
| `mixed-all-to-go` | mixed -> go | PASS |
| `mixed-no-python-to-python` | mixed -> python | PASS |
| `mixed-all-to-python-rust-go` | mixed -> python+rust+go | PASS |
| `mixed-inventory-and-compatibility` | inventory + matrix | PASS |
| `identified-only-languages-inventory` | c/cpp/csharp/kotlin/swift | IDENTIFIED ONLY |
| `website-to-python` | website -> python | REFUSED (expected) |

## Scope and honesty notes

- Semantic frontends today: TypeScript, JSDoc-typed JavaScript, Python, Go, Java, Rust, C, C++ (documented subsets only).
- Targets today: Python dataclasses, Rust module, Go module.
- C#, Kotlin, Swift, HTML, and CSS are identified-only (C and C++ gained semantic frontends; see the `c-to-*` and `cpp-to-*` scenarios).
- Mixed conversions publish per-language subprojects; cross-language calls are not merged into one unified application.
- Unsupported constructs refuse with diagnostics and publish nothing.

## Growing this branch

Each new capability lands on `main` first (with its behavior test), then a new scenario folder is added here with its real input/output evidence. Next gaps to close, one scenario at a time: C#/Kotlin/Swift frontends, untyped JavaScript, broader per-language subsets, framework adapters (web/TUI/desktop/server), and whole-application conversion.
