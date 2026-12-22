//! Std-only statistical benchmark (no extra dependencies): runs each workload many
//! times and reports min / median / p95 / max. Run with `cargo bench -p universal-project`.
//! Numbers are only meaningful relative to the machine that produced them; record the
//! environment (printed below) alongside any figure you quote.

use std::time::{Duration, Instant};
use universal_project::{
    extract_go_semantic_ir, extract_python_semantic_ir, extract_typescript_semantic_ir,
};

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

fn measure(name: &str, iterations: usize, mut work: impl FnMut()) {
    work(); // warm-up
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let started = Instant::now();
        work();
        samples.push(started.elapsed());
    }
    samples.sort();
    let at = |q: f64| -> Duration { samples[((samples.len() - 1) as f64 * q) as usize] };
    println!(
        "{name:<34} n={iterations:<4} min={:>9.3?} median={:>9.3?} p95={:>9.3?} max={:>9.3?}",
        samples[0],
        at(0.5),
        at(0.95),
        samples[samples.len() - 1]
    );
}

fn main() {
    println!(
        "environment: {} {} cpus={} profile=release (cargo bench)",
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::thread::available_parallelism().map_or(1, |n| n.get())
    );
    for modules in [1usize, 20, 100] {
        let ts = typescript_project(modules);
        measure(
            &format!("typescript semantic IR, {modules} modules"),
            30,
            || {
                std::hint::black_box(extract_typescript_semantic_ir(&ts).unwrap());
            },
        );
        let go = go_project(modules);
        measure(&format!("go semantic IR, {modules} modules"), 30, || {
            std::hint::black_box(extract_go_semantic_ir(&go).unwrap());
        });
        let py = python_project(modules);
        measure(
            &format!("python semantic IR, {modules} modules"),
            30,
            || {
                std::hint::black_box(extract_python_semantic_ir(&py).unwrap());
            },
        );
    }
    let ir = extract_typescript_semantic_ir(&typescript_project(100)).unwrap();
    measure("IR validate, 100 ts modules", 30, || {
        std::hint::black_box(ir.validate());
    });
    let json = serde_json::to_string(&ir).unwrap();
    measure("IR serialize, 100 ts modules", 30, || {
        std::hint::black_box(serde_json::to_string(&ir).unwrap());
    });
    measure("IR strict deserialize, 100 ts modules", 30, || {
        std::hint::black_box(serde_json::from_str::<universal_core::SemanticIr>(&json).unwrap());
    });
}
