# Benchmarks

Reproduce: `cargo bench -p universal-project --bench frontends` (std-only harness, no extra
dependencies). Each workload runs 30 times after one warm-up; min / median / p95 / max are reported.
Discovery, manifest-inventory, syntax-parse and cache-key workloads run 10-20 times because they
are slower per iteration.

The bench prints its environment (OS, architecture, logical CPUs, profile, `rustc`, package
version, harness and recording time) and its fixtures before any number. Set
`UNIVERSAL_BENCH_BASELINE=<file>` to write the same samples as JSON
(`environment`, `fixtures`, `samples` with nanosecond min/median/p95/max) for reproducible
comparison between runs and machines. A recorded baseline is stored in
`benches/baseline-windows-x86_64-2026-12-23.json`; `benches/README.md` explains how to
regenerate and compare them.

## Recorded run (2026-12-23, current bench)

- Windows 11 (MSVC), x86_64, 16 logical CPUs, Rust 1.99.1, `bench` (optimized) profile.
- Shared development machine: absolute values are noisy and are not a performance claim. Re-run on
  your hardware.
- Fixtures are deterministic synthetic projects: TypeScript modules (interface, enum, two
  functions), Python modules (enum, class with a method, function), Go modules (struct with a
  method, function), plus a materialized on-disk TypeScript project (package.json + 100 modules)
  for discovery, syntax parsing and fingerprinting.

| Workload | median | p95 |
|---|---|---|
| TypeScript semantic IR, 1 module | 0.377 ms | 0.824 ms |
| Go semantic IR, 1 module | 0.189 ms | 0.493 ms |
| Python semantic IR, 1 module | 0.448 ms | 0.675 ms |
| TypeScript semantic IR, 20 modules | 7.68 ms | 8.71 ms |
| Go semantic IR, 20 modules | 6.25 ms | 8.08 ms |
| Python semantic IR, 20 modules | 10.24 ms | 11.44 ms |
| TypeScript semantic IR, 100 modules | 34.2 ms | 40.9 ms |
| Go semantic IR, 100 modules | 31.0 ms | 33.8 ms |
| Python semantic IR, 100 modules | 50.7 ms | 52.8 ms |
| Discovery (`analyze_project`), 100 modules on disk | 0.900 ms | 1.011 ms |
| Manifest inventory, 100 modules | 1.18 ms | 1.30 ms |
| Syntax parse (Tree-sitter TypeScript), 100 modules | 35.0 ms | 37.0 ms |
| Cache-key hash (`file_fingerprint`), 100 modules | 9.03 ms | 9.94 ms |
| IR validate, 100 TypeScript modules | 2.25 ms | 3.14 ms |
| IR serialize, 100 TypeScript modules | 118 ms | 124 ms |
| IR strict deserialize, 100 TypeScript modules | 31.8 ms | 34.5 ms |

## Findings

- Frontends scale roughly linearly with module count in this range.
- IR **serialization dominates** every other measured operation (~118 ms for 100 small modules,
  ~3.4x the 35 ms syntax parse) and has a wide spread: it builds an intermediate
  `serde_json::Value` tree. This is the first optimization target if IR is persisted or cached at
  scale. A streaming rewrite must preserve sorted key order because fingerprints depend on it.
- Discovery and manifest inventory are sub-millisecond to low-millisecond for 100 modules, so
  directory scanning is not a bottleneck at this scale.
- The cache-key hash over the same 100 modules is ~9 ms. That cost is paid on every conversion
  start and is the price of content-based invalidation; the module cache saves far more than it.
- Application-level workloads (planning, backend generation, publishing, multi-target
  generation, plugin invocation and module-cache hit/miss) are measured separately by
  `crates/universal-application/benches/workloads.rs`; see the recorded run below.

## Application workloads (2026-12-23, Windows)

Reproduce: `cargo test --benches -p universal-application --locked --bench workloads -- --nocapture`
(test-harness bench target, std-only, no extra dependencies; warm-up plus 5 samples per
workload). The harness prints its environment and fixture before any number.

- Windows 11 (MSVC), x86_64, 16 logical CPUs, Rust 1.99.1, **unoptimized debug profile** (it
  runs through the test harness, so it does not need a release build or extra disk).
- Fixture: 12 TypeScript modules with cross-module interface imports, materialized on disk,
  converted to Python and/or Rust module targets.
- Shared development machine: values are noisy and are not a performance claim.

| Workload | median | min | max |
|---|---|---|---|
| Planning (`create_plan`) | 88.31 ms | 85.29 ms | 92.72 ms |
| Backend generation: Python module (IR cached) | 180.93 ms | 175.24 ms | 201.38 ms |
| Backend generation: Rust module (IR cached) | 194.46 ms | 190.88 ms | 322.56 ms |
| Publishing (stage + report + publish, output cached) | 187.83 ms | 172.32 ms | 320.12 ms |
| Multi-target generation: Python + Rust | 204.92 ms | 201.41 ms | 211.11 ms |
| Plugin invocation: external backend (end-to-end) | 161.75 ms | 160.27 ms | 165.86 ms |
| Module cache miss (changed source: parse+generate+publish) | 195.99 ms | 194.29 ms | 198.77 ms |
| Module cache hit (unchanged source: IR+output reused) | 179.50 ms | 175.08 ms | 182.24 ms |

Findings:

- The cache hit saves only ~8% here: most of a conversion is staging, writing manifest/report/
  provenance and publishing, not IR extraction or code generation. That is the honest limit of
  in-memory output reuse for small projects; the cache matters most for large projects and for
  repeated conversions inside one long-running process (MCP server, watch mode).
- Planning is dominated by reading and fingerprinting the project once.
- A CLI invocation is a new process, so in-memory module caches start empty; the persistent plan
  cache is the only cross-process reuse.

## Historical runs

### First frontend/IR benchmark (2026-12-21)

- Linux x86_64 container, 4 logical CPUs, Rust 1.97.0, `bench` profile.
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

Different machine and compiler from the current run; do not compare them as a speed claim.

### Go frontend and regression gate (2026-12-22)

The first Go measurement showed 20 -> 100 modules growing 9.3x (median 2.2 ms -> 20.6 ms): quadratic,
because each struct rescanned every file for its methods. Methods are now grouped in one pass; 100
modules take ~8.2 ms median (same container, noisy). Go: 1 module ~0.08 ms, 20 modules ~1.9 ms, 100
modules ~8.2 ms.

`frontends_scale_roughly_linearly_with_module_count`
(crates/universal-project/tests/frontend_properties.rs) gates this for Go, Python and TypeScript by
comparing 200 vs 40 modules (ratio < 12; linear ~5, quadratic ~25). It fails (15.3x) on the old Go
code. It is a ratio test, not an absolute-time baseline, so it can still flake on a very noisy host.

### End-to-end conversion (CLI, release build)

Measured with `date`-based wall clock, 3 runs each, Linux container (Python → Rust, 200 modules /
600 declarations, ~210 output files including manifest, provenance and report):

| Version | convert, 200 modules | `--version` startup |
|---|---|---|
| Before | ~0.25 s | 3 ms |
| After removing whole-IR JSON serialization used only to size the module cache | ~0.075 s (3.3x faster) | 3 ms |

For scale, `rustc --emit=metadata` on the generated 200-module crate takes ~0.48 s, so conversion is
not the bottleneck. The remaining profile (callgrind, 40 modules) is flat: Tree-sitter parsing ~15%,
then `memset`, SipHash (`HashMap`), SHA-256 (fingerprints) and allocation. The module cache size
bound is an estimate (64 bytes of IR per source byte) rather than an exact serialized size.

## Caches

The compiler caches are bounded and inspectable:

- `universal cache stats [--json]` reports the persistent plan cache (entries, bytes, limits,
  schema status, root) and this process's in-memory cache counters.
- `universal cache inspect [--json]` lists plan-cache entries with size and modification time.
- `universal cache clear --confirm UNIVERSAL-CACHE-CLEAR-CONFIRMED [--json]` removes the shared
  persistent cache directory (plan cache and module-output disk cache).

Cache keys mix the source (whole-project content digest), the frontend/backend plugin manifests,
the target configuration, the compiler version, the IR schema and IR version, the plugin API
version, a cache-key schema version and the host OS/architecture. In-memory entries are
digest-checked before reuse and are evicted oldest-first when the entry or byte cap is reached.
The module IR cache (32 entries / 32 MiB) and the module output cache (16 entries / 16 MiB) also
verify a payload digest before reuse: a tampered or corrupted entry is discarded and recomputed,
never returned. The module output cache falls back to a persistent on-disk level (64 entries /
64 MiB, 16 MiB per entry) under the shared cache directory, so reuse survives across processes;
disk entries carry their own schema marker and are digest-verified before reuse.
The output cache key additionally binds the whole-IR digest, the project name,
the output strategy, the target role/configuration and the identity, version and bundle SHA-256
of every plugin that can influence output. The persistent plan cache is capped at 256 entries /
64 MiB, entries are fully compared before a hit is reported, writes are atomic, and a schema
marker migrates or bypasses incompatible entries. The in-memory cache list is available to Rust
callers through `universal_application::cache_snapshots`.
