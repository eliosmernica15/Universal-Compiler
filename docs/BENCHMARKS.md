# Benchmarks

Reproduce: `cargo bench -p universal-project --bench frontends` (std-only harness, no extra dependencies).
Each workload runs 30 times after one warm-up; min / median / p95 / max are reported.

## Recorded run

- Date: 2026-12-21; Linux x86_64 container, 4 logical CPUs, Rust 1.97.0, `bench` (optimized) profile.
- Shared cloud container: absolute values are noisy and not a performance claim. Re-run on your hardware.
- Workload: synthetic projects of N small modules (an interface/class, an enum, two functions each).

| Workload | median | p95 |
|---|---|---|
| TypeScript semantic IR, 1 module | 0.20 ms | 0.25 ms |
| Python semantic IR, 1 module | 0.22 ms | 0.27 ms |
| TypeScript semantic IR, 20 modules | 2.1 ms | 2.7 ms |
| Python semantic IR, 20 modules | 2.6 ms | 2.9 ms |
| TypeScript semantic IR, 100 modules | 8.7 ms | 10.8 ms |
| Python semantic IR, 100 modules | 13.7 ms | 13.9 ms |
| IR validate (100 TS modules) | 1.0 ms | 1.0 ms |
| IR serialize (100 TS modules) | 70 ms | 123 ms |
| IR strict deserialize (100 TS modules) | 24 ms | 38 ms |

## Findings

- Frontends scale roughly linearly with module count in this range.
- IR **serialization is ~8x slower than parsing the source** and has a wide p95: it builds an intermediate
  `serde_json::Value` tree. This is the first optimization target if IR is persisted or cached at scale.
- Not yet benchmarked: backends, transactions, plugin invocation, cache hit/miss, multi-target generation, discovery.

## End-to-end conversion (CLI, release build)

Measured with `date`-based wall clock, 3 runs each, same container as above (Python → Rust, 200 modules / 600 declarations,
~210 output files incl. manifest, provenance and report):

| Version | convert, 200 modules | `--version` startup |
|---|---|---|
| Before | ~0.25 s | 3 ms |
| After removing whole-IR JSON serialization used only to size the module cache | ~0.075 s (3.3x faster) | 3 ms |

For scale, `rustc --emit=metadata` on the generated 200-module crate takes ~0.48 s, so conversion is not the bottleneck.

Remaining profile (callgrind, 40 modules) is flat: tree-sitter parsing ~15%, then `memset`, SipHash (`HashMap`), SHA-256 (fingerprints),
and allocation. No single dominant hotspot remains; further gains need targeted work (e.g. a faster hasher, fewer clones).
The cache size bound is now an estimate (64 bytes of IR per source byte) instead of an exact serialized size.
