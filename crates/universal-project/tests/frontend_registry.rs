//! Acceptance tests for the multi-frontend registry and Project IR assembly
//! (master plan sections 6 and 7, Phase 2/3 gates).

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use universal_project::{
    assemble_project_ir, descriptor_catalog, frontend_descriptor, frontend_descriptors,
    read_project_inventory, read_project_inventory_with_options, run_frontends, FrontendStatus,
    InventoryOptions, SelectionRequest,
};

fn acceptance_fixture() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inventory/acceptance")
}

/// A small, self-contained project with one valid source file in each of the
/// four standalone semantic frontends (no packages/imports/dynamic constructs).
fn four_language_fixture() -> std::path::PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let sequence = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        ".universal-frontend-registry-{}-{nonce}-{sequence}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("app.ts"),
        "export function answer(): number {\n  return 42;\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("service.py"),
        "def add(a: int, b: int) -> int:\n    return a + b\n",
    )
    .unwrap();
    std::fs::write(
        root.join("worker.go"),
        "package p\n\nfunc Add(a int64, b int64) int64 {\n\treturn a + b\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("Main.java"),
        "public final class Main {\n    public static int add(int a, int b) {\n        return a + b;\n    }\n}\n",
    )
    .unwrap();
    root
}

#[test]
fn registry_declares_seventeen_bounded_frontends_with_honest_statuses() {
    let descriptors = frontend_descriptors();
    assert_eq!(descriptors.len(), 17);
    for language in [
        "typescript",
        "javascript",
        "python",
        "go",
        "java",
        "rust",
        "c",
        "cpp",
        "csharp",
        "kotlin",
        "dart",
        "swift",
        "scala",
        "zig",
        "php",
        "vbnet",
        "objective-c",
    ] {
        let descriptor = frontend_descriptor(language).expect("registered frontend");
        assert_eq!(descriptor.status, FrontendStatus::Partial);
        assert_eq!(
            descriptor.semantic_profile,
            universal_core::semantic_profile_for(language).unwrap()
        );
    }
    let catalog = descriptor_catalog();
    assert_eq!(catalog["frontends"].as_array().unwrap().len(), 17);
    assert_eq!(catalog["status_vocabulary"].as_array().unwrap().len(), 8);
}

#[test]
fn mixed_language_groups_run_all_frontends_in_one_request() {
    let root = four_language_fixture();
    let inventory = read_project_inventory(&root).expect("inventory");
    let languages = inventory
        .language_groups
        .iter()
        .filter(|group| frontend_descriptor(&group.language).is_some())
        .map(|group| group.language.clone())
        .collect::<Vec<_>>();
    for expected in ["typescript", "python", "go", "java"] {
        assert!(
            languages.contains(&expected.to_string()),
            "missing {expected}"
        );
    }
    let selection = SelectionRequest::default()
        .resolve(&inventory)
        .expect("selection");
    let results = run_frontends(&inventory, &selection, &AtomicBool::new(false))
        .expect("all four frontends succeed");
    assert_eq!(results.len(), 4);
    let mut seen = BTreeSet::new();
    for result in &results {
        assert!(seen.insert(result.language_id.clone()));
        assert!(result
            .feature_evidence
            .iter()
            .any(|evidence| evidence.feature == "semantic-frontend"));
        for (file_id, _) in &result.source_files {
            assert!(selection.selected_files.contains(file_id));
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn project_ir_assembles_preserving_boundaries_and_round_trips() {
    let root = four_language_fixture();
    let inventory = read_project_inventory(&root).expect("inventory");
    let selection = SelectionRequest::default()
        .resolve(&inventory)
        .expect("selection");
    let results =
        run_frontends(&inventory, &selection, &AtomicBool::new(false)).expect("frontends");
    let project_ir = assemble_project_ir(&inventory, results).expect("assembled Project IR");
    assert!(project_ir.validate().is_valid());
    assert_eq!(project_ir.language_units.len(), 4);
    assert_eq!(project_ir.source_map.entries.len(), inventory.files.len());
    let json = project_ir.to_json_string().expect("serialize");
    let decoded = universal_core::ProjectIr::from_stored_json_str(&json).expect("strict decode");
    assert_eq!(decoded, project_ir);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn unsupported_selected_group_fails_closed_without_partial_publication() {
    let inventory = read_project_inventory(&acceptance_fixture()).expect("inventory");
    // The acceptance fixture's Java file uses `package`, which the bounded
    // Java frontend refuses. Selecting it alongside a supported TypeScript
    // file must fail the whole preflight rather than return partial results.
    let selection = SelectionRequest {
        files: vec![
            "web/src/app.ts".to_string(),
            "jvm/src/main/java/com/example/Main.java".to_string(),
        ],
        ..SelectionRequest::default()
    }
    .resolve(&inventory)
    .expect("selection");
    assert!(selection.languages.contains(&"java".to_string()));
    let result = run_frontends(&inventory, &selection, &AtomicBool::new(false));
    assert!(
        result.is_err(),
        "unsupported Java source must not be published"
    );
}

#[test]
fn cancellation_is_honored_before_frontend_execution() {
    let inventory = read_project_inventory(&acceptance_fixture()).expect("inventory");
    let selection = SelectionRequest {
        files: vec!["web/src/app.ts".to_string()],
        ..SelectionRequest::default()
    }
    .resolve(&inventory)
    .expect("selection");
    let cancelled = AtomicBool::new(true);
    assert!(run_frontends(&inventory, &selection, &cancelled).is_err());
}

#[test]
fn inventory_options_keep_additive_behavior() {
    let options = InventoryOptions::default();
    let inventory = read_project_inventory_with_options(&acceptance_fixture(), &options)
        .expect("inventory with default options");
    assert!(!inventory.components.is_empty());
    assert!(!inventory.language_groups.is_empty());
}
