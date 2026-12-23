//! Std-only statistical benchmark (no extra dependencies): runs each workload many
//! times and reports min / median / p95 / max. Run with
//! `cargo bench -p universal-project --bench frontends`.
//!
//! Every reported figure belongs to the machine, compiler and profile printed in the
//! environment block. Set `UNIVERSAL_BENCH_BASELINE=<file>` to also write the samples as
//! JSON so runs, and machines, can be compared without copying console output.
//!
//! Covered here (this crate's boundaries): project discovery, manifest inventory,
//! TypeScript syntax parsing, the three semantic frontends, IR validation, IR
//! serialization/deserialization and cache-key hashing. Planning, backend generation,
//! publishing, multi-target generation, plugin invocation and module-cache hit/miss live
//! in `universal-application` and are not measured by this bench target.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use universal_project::{
    analyze_manifest_inventory, analyze_project, extract_go_semantic_ir,
    extract_python_semantic_ir, extract_typescript_semantic_ir, file_fingerprint,
    parse_typescript_syntax,
};

static TEMPORARY_COUNTER: AtomicU64 = AtomicU64::new(0);

fn typescript_project(modules: usize) -> Vec<(String, Vec<u8>)> {
    (0..modules)
        .map(|index| {
            let source = format!(
                "export interface Item{index} {{ id: string; qty: number; }}\n\
                 export enum Kind{index} {{ A, B, C }}\n\
                 export function total{index}(n: number): number {{\n  let sum: number = 0;\n  let i: number = 0;\n  while (i < n) {{ sum = sum + i; i = i + 1; }}\n  return sum;\n}}\n\
                 export function classify{index}(x: number): string {{\n  if (x > 0) {{ return \"pos\"; }}\n  return \"other\";\n}}\n"
            );
            (format!("m{index}.ts"), source.into_bytes())
        })
        .collect()
}

fn python_project(modules: usize) -> Vec<(String, Vec<u8>)> {
    (0..modules)
        .map(|index| {
            let source = format!(
                "from enum import Enum, auto\n\n\nclass Kind{index}(Enum):\n    A = auto()\n    B = auto()\n\n\n\
                 class Counter{index}:\n    count: int\n\n    def __init__(self, count: int) -> None:\n        self.count = count\n\n    def bump(self, by: int) -> int:\n        self.count = self.count + by\n        return self.count\n\n\n\
                 def total{index}(n: int) -> int:\n    t: int = 0\n    i: int = 0\n    while i < n:\n        t = t + i\n        i = i + 1\n    return t\n"
            );
            (format!("m{index}.py"), source.into_bytes())
        })
        .collect()
}

fn go_project(modules: usize) -> Vec<(String, Vec<u8>)> {
    (0..modules)
        .map(|index| {
            let source = format!(
                "package p\n\ntype Counter{index} struct {{\n\tcount int64\n}}\n\n\
                 func (c *Counter{index}) Bump(by int64) int64 {{\n\tc.count += by\n\treturn c.count\n}}\n\n\
                 func Total{index}(n int64) int64 {{\n\tt := int64(0)\n\ti := int64(0)\n\tfor i < n {{\n\t\tt += i\n\t\ti++\n\t}}\n\treturn t\n}}\n"
            );
            (format!("m{index}.go"), source.into_bytes())
        })
        .collect()
}

fn temporary_directory(label: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = TEMPORARY_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "universal-bench-{label}-{}-{nonce}-{counter}",
        std::process::id()
    ));
    std::fs::create_dir_all(&path).expect("benchmark fixture directory");
    path
}

/// A realistic on-disk project: one manifest plus N TypeScript modules, so discovery,
/// syntax parsing and fingerprinting walk a real directory instead of an in-memory list.
fn materialize_typescript_project(modules: usize) -> PathBuf {
    let root = temporary_directory("ts-project");
    std::fs::write(
        root.join("package.json"),
        br#"{"name":"universal-bench-fixture","version":"1.0.0","dependencies":{"typescript":"^5.0.0"},"devDependencies":{"vitest":"^2.0.0"}}"#,
    )
    .expect("fixture manifest");
    for (name, contents) in typescript_project(modules) {
        std::fs::write(root.join(name), contents).expect("fixture module");
    }
    root
}

struct Sample {
    name: String,
    iterations: usize,
    min: Duration,
    median: Duration,
    p95: Duration,
    max: Duration,
}

fn measure(samples: &mut Vec<Sample>, name: &str, iterations: usize, mut work: impl FnMut()) {
    work(); // warm-up
    let mut elapsed = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let started = Instant::now();
        work();
        elapsed.push(started.elapsed());
    }
    elapsed.sort();
    let at = |q: f64| -> Duration { elapsed[((elapsed.len() - 1) as f64 * q) as usize] };
    let sample = Sample {
        name: name.to_string(),
        iterations,
        min: elapsed[0],
        median: at(0.5),
        p95: at(0.95),
        max: elapsed[elapsed.len() - 1],
    };
    println!(
        "{:<44} n={:<4} min={:>9.3?} median={:>9.3?} p95={:>9.3?} max={:>9.3?}",
        sample.name, sample.iterations, sample.min, sample.median, sample.p95, sample.max
    );
    samples.push(sample);
}

fn environment() -> serde_json::Value {
    let rustc = std::process::Command::new("rustc")
        .arg("--version")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|version| version.trim().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let recorded_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    serde_json::json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "family": std::env::consts::FAMILY,
        "logical_cpus": std::thread::available_parallelism().map_or(1, |count| count.get()),
        "profile": if cfg!(debug_assertions) { "dev" } else { "bench (optimized)" },
        "rustc": rustc,
        "universal_project_version": env!("CARGO_PKG_VERSION"),
        "harness": "std-only manual sampler; 1 warm-up then N samples",
        "recorded_at_unix_seconds": recorded_at
    })
}

fn main() {
    let mut samples = Vec::new();
    let environment = environment();
    println!("environment: {}", environment);
    println!(
        "fixtures: deterministic synthetic TypeScript/Python/Go modules (interface/class/struct, enum, method, functions) and a materialized on-disk TypeScript project"
    );

    for modules in [1usize, 20, 100] {
        let ts = typescript_project(modules);
        measure(
            &mut samples,
            &format!("typescript semantic IR, {modules} modules"),
            30,
            || {
                std::hint::black_box(extract_typescript_semantic_ir(&ts).unwrap());
            },
        );
        let go = go_project(modules);
        measure(
            &mut samples,
            &format!("go semantic IR, {modules} modules"),
            30,
            || {
                std::hint::black_box(extract_go_semantic_ir(&go).unwrap());
            },
        );
        let py = python_project(modules);
        measure(
            &mut samples,
            &format!("python semantic IR, {modules} modules"),
            30,
            || {
                std::hint::black_box(extract_python_semantic_ir(&py).unwrap());
            },
        );
    }

    let project = materialize_typescript_project(100);
    measure(
        &mut samples,
        "discovery (analyze_project), 100 modules",
        10,
        || {
            std::hint::black_box(analyze_project(&project).unwrap());
        },
    );
    measure(&mut samples, "manifest inventory, 100 modules", 10, || {
        std::hint::black_box(analyze_manifest_inventory(&project).unwrap());
    });
    measure(
        &mut samples,
        "syntax parse (tree-sitter typescript), 100 modules",
        10,
        || {
            std::hint::black_box(parse_typescript_syntax(&project).unwrap());
        },
    );
    measure(
        &mut samples,
        "cache-key hash (file_fingerprint), 100 modules",
        20,
        || {
            std::hint::black_box(file_fingerprint(&project).unwrap());
        },
    );

    let ir = extract_typescript_semantic_ir(&typescript_project(100)).unwrap();
    measure(&mut samples, "IR validate, 100 ts modules", 30, || {
        std::hint::black_box(ir.validate());
    });
    let json = serde_json::to_string(&ir).unwrap();
    measure(&mut samples, "IR serialize, 100 ts modules", 30, || {
        std::hint::black_box(serde_json::to_string(&ir).unwrap());
    });
    measure(
        &mut samples,
        "IR strict deserialize, 100 ts modules",
        30,
        || {
            std::hint::black_box(
                serde_json::from_str::<universal_core::SemanticIr>(&json).unwrap(),
            );
        },
    );

    println!(
        "not measured by this crate's bench target: planning, backend generation, publishing, multi-target generation, plugin invocation, module-cache hit/miss"
    );

    std::fs::remove_dir_all(&project).expect("benchmark fixture cleanup");

    if let Some(path) = std::env::var_os("UNIVERSAL_BENCH_BASELINE") {
        let path = PathBuf::from(path);
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent).expect("baseline output directory");
        }
        let samples = samples
            .iter()
            .map(|sample| {
                serde_json::json!({
                    "name": sample.name,
                    "iterations": sample.iterations,
                    "min_ns": sample.min.as_nanos() as u64,
                    "median_ns": sample.median.as_nanos() as u64,
                    "p95_ns": sample.p95.as_nanos() as u64,
                    "max_ns": sample.max.as_nanos() as u64
                })
            })
            .collect::<Vec<_>>();
        let baseline = serde_json::json!({
            "schema_version": 1,
            "environment": environment,
            "fixtures": [
                "typescript_project(n): deterministic N modules, one interface, one enum, two functions each",
                "python_project(n): deterministic N modules, one enum, one class with a method, one function each",
                "go_project(n): deterministic N modules, one struct with a method, one function each",
                "materialized typescript project: package.json plus 100 modules on disk"
            ],
            "samples": samples
        });
        let bytes = serde_json::to_vec_pretty(&baseline).expect("baseline JSON");
        std::fs::write(&path, bytes).expect("baseline output file");
        println!("baseline written to {}", path.display());
    }
}
