//! Std-only application-level workloads: planning, backend generation, publishing,
//! multi-target generation, external plugin dispatch and module cache hit/miss.
//!
//! Run with `cargo test --benches -p universal-application --locked -- --nocapture`.
//! This is a test-harness bench target (no `[[bench]]` entry is needed or allowed
//! here): every workload is a `#[test]` that prints its samples, so
//! `cargo test --benches` compiles and runs it on any machine without a release
//! build. Absolute times belong to the printed environment and are not a claim.
//!
//! The fixture is a 12-module TypeScript project with cross-module imports,
//! materialized in a temporary directory and removed afterwards.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use universal_application::{ExternalBackend, ModuleTarget, UniversalApplication};
use universal_core::{ArchitectureSpec, SemanticIr, TargetSpec};
use universal_plugin_api::GeneratedFile;

static TEMPORARY_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temporary_directory(label: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = TEMPORARY_COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "universal-app-bench-{label}-{}-{nonce}-{counter}",
        std::process::id()
    ));
    std::fs::create_dir_all(&path).expect("benchmark fixture directory");
    path
}

fn fixture_module(index: usize) -> String {
    let import = if index == 0 {
        String::new()
    } else {
        format!(
            "import {{ Item{} }} from \"./m{}\";\n",
            index - 1,
            index - 1
        )
    };
    let field = if index == 0 {
        "id: string; qty: number;".to_string()
    } else {
        format!("id: string; base: Item{};", index - 1)
    };
    format!(
        "{import}export interface Item{index} {{ {field} }}\n\
         export enum Kind{index} {{ A, B, C }}\n\
         export function total{index}(n: number): number {{\n  let sum: number = 0;\n  let i: number = 0;\n  while (i < n) {{ sum = sum + i; i = i + 1; }}\n  return sum;\n}}\n\
         export function classify{index}(x: number): string {{\n  if (x > 0) {{ return \"pos\"; }}\n  return \"other\";\n}}\n"
    )
}

/// A realistic on-disk project: N TypeScript modules with cross-module imports.
fn materialize_project(modules: usize, label: &str) -> PathBuf {
    let root = temporary_directory(label);
    for index in 0..modules {
        std::fs::write(root.join(format!("m{index}.ts")), fixture_module(index))
            .expect("fixture module");
    }
    root
}

fn target(language: &str, framework: Option<&str>, platform: Option<&str>) -> TargetSpec {
    TargetSpec {
        language: language.to_string(),
        framework: framework.map(str::to_string),
        platform: platform.map(str::to_string),
    }
}

fn spec_with(project_name: &str, targets: Vec<(&str, TargetSpec)>) -> ArchitectureSpec {
    ArchitectureSpec {
        schema_version: 1,
        project_name: project_name.to_string(),
        mode: "convert".to_string(),
        targets: targets
            .into_iter()
            .map(|(role, target)| (role.to_string(), target))
            .collect::<BTreeMap<_, _>>(),
        output_strategy: "new-directory".to_string(),
    }
}

fn python_spec(project_name: &str) -> ArchitectureSpec {
    spec_with(
        project_name,
        vec![(
            "backend",
            target("python", Some("dataclasses"), Some("server")),
        )],
    )
}

fn rust_spec(project_name: &str) -> ArchitectureSpec {
    spec_with(
        project_name,
        vec![("backend", target("rust", Some("module"), Some("library")))],
    )
}

fn multi_spec(project_name: &str) -> ArchitectureSpec {
    spec_with(
        project_name,
        vec![
            (
                "backend",
                target("python", Some("dataclasses"), Some("server")),
            ),
            ("shared", target("rust", Some("module"), Some("library"))),
        ],
    )
}

fn plugin_spec(project_name: &str) -> ArchitectureSpec {
    spec_with(
        project_name,
        vec![(
            "backend",
            target("python", Some("plugin:bench-backend"), None),
        )],
    )
}

/// Minimal deterministic external backend: proves dispatch without doing work.
struct BenchBackend;

impl ExternalBackend for BenchBackend {
    fn id(&self) -> &str {
        "bench-backend"
    }

    fn version(&self) -> Option<&str> {
        Some("0.1.0")
    }

    fn bundle_digest(&self) -> Option<&str> {
        Some("bench-backend-bundle-digest")
    }

    fn generate(&self, ir: &SemanticIr) -> Result<Vec<GeneratedFile>, String> {
        Ok(vec![GeneratedFile {
            relative_path: "backend/bench_generated.py".to_string(),
            contents: format!("# generated from {} modules\n", ir.modules.len()),
        }])
    }
}

struct Sample {
    name: String,
    iterations: usize,
    min: Duration,
    median: Duration,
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
    samples.push(Sample {
        name: name.to_string(),
        iterations,
        min: elapsed[0],
        median: at(0.5),
        max: elapsed[elapsed.len() - 1],
    });
}

fn unique_destination(root: &Path) -> PathBuf {
    let counter = TEMPORARY_COUNTER.fetch_add(1, Ordering::Relaxed);
    root.join(format!("out-{counter}"))
}

fn remove_if_exists(path: &Path) {
    if path.exists() {
        std::fs::remove_dir_all(path).expect("benchmark output cleanup");
    }
}

fn print_environment(modules: usize) {
    let rustc = std::process::Command::new("rustc")
        .arg("--version")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_else(|| "unavailable".to_string());
    println!("environment:");
    println!("  os: {} {}", std::env::consts::OS, std::env::consts::ARCH);
    println!(
        "  logical CPUs: {}",
        std::thread::available_parallelism().map_or(0, |value| value.get())
    );
    println!("  profile: test harness (unoptimized debug profile)");
    println!("  rustc: {rustc}");
    println!(
        "  crate: universal-application {}",
        env!("CARGO_PKG_VERSION")
    );
    println!("  harness: std-only #[test] workloads, warm-up + 5 samples each");
    println!(
        "  fixture: {modules} TypeScript modules with cross-module interface imports, materialized on disk"
    );
}

#[test]
fn application_workloads() {
    const MODULES: usize = 12;
    const SAMPLES: usize = 5;
    let app = UniversalApplication;
    let root = materialize_project(MODULES, "project");
    // Outputs must live outside the source tree: publishing inside it would
    // change the source fingerprint mid-conversion.
    let output_root = temporary_directory("output");
    let mut samples = Vec::new();

    measure(&mut samples, "planning (create_plan)", SAMPLES, || {
        app.create_plan(&root, &python_spec("bench-plan"))
            .expect("planning");
    });

    // A unique project name is part of the output-cache key, so each sample is a
    // backend-generation miss while the module IR cache stays warm. The first
    // call is the warm-up that populates the IR cache.
    let mut generation_index = 0usize;
    measure(
        &mut samples,
        "backend generation: Python module (IR cached)",
        SAMPLES,
        || {
            generation_index += 1;
            let destination = unique_destination(&output_root);
            let result = app
                .convert_typescript_module_for_spec(
                    &root,
                    &python_spec(&format!("bench-python-{generation_index}")),
                    &destination,
                )
                .expect("Python generation");
            if generation_index > 1 {
                assert_eq!(result.data.ir_cache_status, "hit");
            }
            assert!(result.data.output_cache_status.contains("miss"));
            remove_if_exists(&destination);
        },
    );

    measure(
        &mut samples,
        "backend generation: Rust module (IR cached)",
        SAMPLES,
        || {
            generation_index += 1;
            let destination = unique_destination(&output_root);
            let result = app
                .convert_typescript_module_for_spec(
                    &root,
                    &rust_spec(&format!("bench-rust-{generation_index}")),
                    &destination,
                )
                .expect("Rust generation");
            assert_eq!(result.data.ir_cache_status, "hit");
            remove_if_exists(&destination);
        },
    );

    // Same key every iteration: generation is reused, so this measures staging,
    // manifest/report writing and publication.
    let mut publish_index = 0usize;
    measure(
        &mut samples,
        "publishing (stage+report+publish, output cached)",
        SAMPLES,
        || {
            publish_index += 1;
            let destination = unique_destination(&output_root);
            let result = app
                .convert_typescript_module_for_spec(
                    &root,
                    &python_spec("bench-publish"),
                    &destination,
                )
                .expect("publication");
            assert_eq!(result.data.ir_cache_status, "hit");
            if publish_index > 1 {
                assert!(
                    result.data.output_cache_status.contains("hit"),
                    "{}",
                    result.data.output_cache_status
                );
            }
            remove_if_exists(&destination);
        },
    );

    measure(
        &mut samples,
        "multi-target generation: Python + Rust",
        SAMPLES,
        || {
            generation_index += 1;
            let destination = unique_destination(&output_root);
            let result = app
                .convert_typescript_module_for_spec(
                    &root,
                    &multi_spec(&format!("bench-multi-{generation_index}")),
                    &destination,
                )
                .expect("multi-target generation");
            assert_eq!(result.data.target, "python-dataclasses,rust-module");
            remove_if_exists(&destination);
        },
    );

    let backend = BenchBackend;
    measure(
        &mut samples,
        "plugin invocation: external backend (end-to-end)",
        SAMPLES,
        || {
            generation_index += 1;
            let destination = unique_destination(&output_root);
            let result = app
                .convert_typescript_module_for_spec_with_backend(
                    &root,
                    &plugin_spec(&format!("bench-plugin-{generation_index}")),
                    &destination,
                    &backend,
                )
                .expect("external backend dispatch");
            assert!(destination.join("backend/bench_generated.py").is_file());
            assert_eq!(result.data.target, "bench-backend");
            remove_if_exists(&destination);
        },
    );

    // Miss: mutate one module so the whole-project content changes.
    let mut miss_index = 0usize;
    let miss_spec = python_spec("bench-cache");
    measure(
        &mut samples,
        "module cache miss (changed source: parse+generate+publish)",
        SAMPLES,
        || {
            miss_index += 1;
            std::fs::write(
                root.join("m0.ts"),
                format!(
                    "{}export function cache_buster_{miss_index}(): number {{ return {miss_index}; }}\n",
                    fixture_module(0)
                ),
            )
            .expect("fixture update");
            let destination = unique_destination(&output_root);
            let result = app
                .convert_typescript_module_for_spec(&root, &miss_spec, &destination)
                .expect("cache miss conversion");
            assert_eq!(result.data.ir_cache_status, "miss");
            assert!(result.data.output_cache_status.contains("miss"));
            remove_if_exists(&destination);
        },
    );

    // Hit: the source is unchanged since the last miss sample.
    measure(
        &mut samples,
        "module cache hit (unchanged source: IR+output reused)",
        SAMPLES,
        || {
            let destination = unique_destination(&output_root);
            let result = app
                .convert_typescript_module_for_spec(&root, &miss_spec, &destination)
                .expect("cache hit conversion");
            assert_eq!(result.data.ir_cache_status, "hit");
            assert!(
                result.data.output_cache_status.contains("hit"),
                "{}",
                result.data.output_cache_status
            );
            remove_if_exists(&destination);
        },
    );

    print_environment(MODULES);
    println!("\nworkloads (sampled {SAMPLES} times after one warm-up):");
    println!(
        "{:<62} {:>10} {:>10} {:>10}",
        "workload", "median", "min", "max"
    );
    for sample in &samples {
        println!(
            "{:<62} {:>10} {:>10} {:>10}",
            sample.name,
            format!("{:.2?}", sample.median),
            format!("{:.2?}", sample.min),
            format!("{:.2?}", sample.max),
        );
        assert!(sample.iterations == SAMPLES);
    }

    // Sanity: the public target catalog still resolves both built-in targets.
    assert!(universal_application::module_targets(&multi_spec("bench-check")).is_some());
    assert_eq!(
        universal_application::module_targets(&multi_spec("bench-check"))
            .unwrap()
            .len(),
        2
    );
    assert!(matches!(
        universal_application::module_targets(&plugin_spec("bench-check")).unwrap()[0].1,
        ModuleTarget::External(_)
    ));

    std::fs::remove_dir_all(root).expect("benchmark fixture cleanup");
    std::fs::remove_dir_all(output_root).expect("benchmark output cleanup");
}
