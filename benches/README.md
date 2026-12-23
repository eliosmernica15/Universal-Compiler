# Benchmark baselines

The benchmark harness lives in `crates/universal-project/benches/frontends.rs`
(std-only, run with `cargo bench -p universal-project --bench frontends`). This
directory stores recorded baselines as JSON.

`baseline-windows-x86_64-2026-12-23.json` was produced on a shared Windows 11
x86_64 machine (16 logical CPUs, Rust 1.99.1, optimized `bench` profile). It
contains the environment metadata, the deterministic fixture descriptions and
the min/median/p95/max nanoseconds of every workload.

A baseline is a record, not a pass/fail gate:

- Absolute times are only comparable on the same machine, compiler and profile.
- The host was shared, so treat small differences as noise.
- Regenerate with:

  ```text
  set UNIVERSAL_BENCH_BASELINE=C:\path\to\baseline.json   (PowerShell: $env:UNIVERSAL_BENCH_BASELINE = "...")
  cargo bench -p universal-project --bench frontends
  ```

- Compare two JSON baselines field by field. The existing scaling gate
  (`frontends_scale_roughly_linearly_with_module_count` in
  `crates/universal-project/tests/frontend_properties.rs`) is the automated
  regression check; it compares 200 vs 40 modules instead of absolute times.
