//! `cache stats`/`cache inspect` must surface both persistent cache levels.

use std::process::Command;

fn run(args: &[&str]) -> serde_json::Value {
    let output = Command::new(env!("CARGO_BIN_EXE_universal"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "cache command failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn cache_stats_and_inspect_report_the_module_output_disk_cache() {
    let stats = run(&["cache", "stats", "--json"]);
    assert_eq!(stats["schema_version"], 1);
    let disk = &stats["module_output_disk"];
    assert_eq!(disk["schema_version"], 1);
    assert_eq!(disk["max_entries"], 64);
    assert_eq!(disk["max_bytes"], 64 * 1024 * 1024);
    assert!(disk["entries"].is_u64(), "{stats}");
    assert!(disk["root"].is_string(), "{stats}");
    // The persistent level is reported once, not duplicated among the
    // process-local caches.
    let in_process = stats["in_process"].as_array().unwrap();
    assert!(in_process
        .iter()
        .all(|snapshot| snapshot["name"] != "module-output-disk"));
    let output = in_process
        .iter()
        .find(|snapshot| snapshot["name"] == "module-output")
        .unwrap();
    assert_eq!(output["persistent"], false);

    let inspect = run(&["cache", "inspect", "--json"]);
    assert_eq!(inspect["module_output_disk"]["schema_version"], 1);
    let entries = inspect["module_output_disk_entries"].as_array().unwrap();
    assert_eq!(
        entries.len() as u64,
        inspect["module_output_disk"]["entries"].as_u64().unwrap()
    );
}
