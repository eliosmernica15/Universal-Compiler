//! N x M source-group / target-output compatibility analysis and preflight
//! (master plan sections 9 and 11).
//!
//! Every cell is computed from registered frontend descriptors, registered
//! target descriptors and the tested conversion-pair list. A status is never
//! inferred merely because both a frontend and a backend exist: only pairs
//! with checked-in behavior evidence are marked `PARTIAL`/`VERIFIED`; all
//! others are `BLOCKED` with an explicit diagnostic.

use std::collections::BTreeSet;

use universal_config::{target_descriptor, OutputSpec, UnsupportedSourcePolicy};
use universal_project::{
    canonical_language_id, descriptor_catalog, frontend_descriptor, ProjectSourceInventory,
    SelectionResolution,
};

/// Conversion pairs with checked-in behavior evidence (see
/// `docs/SUPPORTED-MATRIX.md` and `docs/SEMANTIC-COMPATIBILITY.md`).
const VERIFIED_PAIRS: &[(&str, &str)] = &[
    ("typescript", "python-dataclasses-module"),
    ("typescript", "rust-module"),
    ("typescript", "go-module"),
    ("python", "rust-module"),
    ("python", "go-module"),
    ("python", "python-dataclasses-module"),
    ("javascript", "python-dataclasses-module"),
    ("javascript", "rust-module"),
    ("javascript", "go-module"),
    ("go", "python-dataclasses-module"),
    ("go", "rust-module"),
    ("go", "go-module"),
    ("java", "python-dataclasses-module"),
    ("java", "rust-module"),
    ("java", "go-module"),
    ("rust", "python-dataclasses-module"),
    ("rust", "rust-module"),
    ("rust", "go-module"),
    ("c", "python-dataclasses-module"),
    ("c", "rust-module"),
    ("c", "go-module"),
    ("cpp", "python-dataclasses-module"),
    ("cpp", "rust-module"),
    ("cpp", "go-module"),
    ("csharp", "python-dataclasses-module"),
    ("csharp", "rust-module"),
    ("csharp", "go-module"),
    ("kotlin", "python-dataclasses-module"),
    ("kotlin", "rust-module"),
    ("kotlin", "go-module"),
    ("dart", "python-dataclasses-module"),
    ("dart", "rust-module"),
    ("dart", "go-module"),
    ("swift", "python-dataclasses-module"),
    ("swift", "rust-module"),
    ("swift", "go-module"),
    ("scala", "python-dataclasses-module"),
    ("scala", "rust-module"),
    ("scala", "go-module"),
    ("zig", "python-dataclasses-module"),
    ("zig", "rust-module"),
    ("zig", "go-module"),
    ("php", "python-dataclasses-module"),
    ("php", "rust-module"),
    ("php", "go-module"),
    ("vbnet", "python-dataclasses-module"),
    ("vbnet", "rust-module"),
    ("vbnet", "go-module"),
    ("objective-c", "python-dataclasses-module"),
    ("objective-c", "rust-module"),
    ("objective-c", "go-module"),
];

pub fn pair_is_tested(language: &str, target_id: &str) -> bool {
    let language = canonical_language_id(language).unwrap_or(language);
    VERIFIED_PAIRS.contains(&(language, target_id))
}

/// Stable target output ID for a configured output entry, matching the target
/// descriptor registry (for example `python-dataclasses`, `rust-module`,
/// `go-module`, or `plugin:<id>`).
pub fn output_target_id(output: &OutputSpec) -> String {
    if let Some(framework) = output.framework.as_deref() {
        if framework.starts_with("plugin:") {
            return framework.to_string();
        }
    }
    let language = output.language.to_ascii_lowercase();
    let profile = output
        .profile
        .as_deref()
        .or(output.framework.as_deref())
        .unwrap_or("module")
        .to_ascii_lowercase();
    match (language.as_str(), profile.as_str()) {
        ("python", "pydantic" | "pydantic-dto") => "python-pydantic-dto".to_string(),
        ("python", _) => "python-dataclasses-module".to_string(),
        ("rust", "dto" | "rust-dto") => "rust-dto-structs".to_string(),
        ("rust", _) => "rust-module".to_string(),
        ("go", _) => "go-module".to_string(),
        _ => format!("{language}-{profile}"),
    }
}

/// Compute a deterministic N x M compatibility matrix over selected source
/// language groups and configured target outputs.
pub fn compatibility_matrix(
    inventory: &ProjectSourceInventory,
    selection: &SelectionResolution,
    outputs: &[OutputSpec],
    unsupported_policy: UnsupportedSourcePolicy,
) -> serde_json::Value {
    let mut languages = BTreeSet::new();
    for file_id in &selection.selected_files {
        if let Some(file) = inventory.files.iter().find(|file| &file.id == file_id) {
            if let Some(language) = &file.language {
                if let Some(canonical) = canonical_language_id(language) {
                    languages.insert(canonical.to_string());
                }
            }
        }
    }
    let cells: Vec<serde_json::Value> = languages
        .into_iter()
        .flat_map(|language| {
            let frontend = frontend_descriptor(&language);
            outputs.iter().map(move |output| {
                let target_id = output_target_id(output);
                let descriptor = target_descriptor(&target_id);
                let tested = pair_is_tested(&language, &target_id);
                let frontend_status = frontend.map(|f| f.status.as_str()).unwrap_or("UNSUPPORTED");
                let backend_status = descriptor
                    .map(|d| format!("{:?}", d.capability_status).to_ascii_uppercase());
                let status = if frontend.is_none() || !tested {
                    "BLOCKED"
                } else if descriptor.is_none() && !target_id.starts_with("plugin:") {
                    "EXPERIMENTAL"
                } else {
                    "PARTIAL"
                };
                let mut diagnostics = Vec::new();
                if frontend.is_none() {
                    diagnostics.push(format!("no semantic frontend for `{language}`"));
                }
                if !tested {
                    diagnostics.push(format!(
                        "source `{language}` to target `{target_id}` has no behavior acceptance evidence"
                    ));
                }
                serde_json::json!({
                    "source_language": language,
                    "target_id": target_id,
                    "output_id": output.id,
                    "output_directory": output.directory,
                    "frontend_id": frontend.map(|f| f.frontend_id),
                    "frontend_status": frontend_status,
                    "backend_status": backend_status,
                    "status": status,
                    "tested_pair": tested,
                    "supported_features": frontend.map(|f| f.supported_features),
                    "known_unsupported": frontend.map(|f| f.known_unsupported),
                    "diagnostics": diagnostics,
                })
            })
        })
        .collect();
    let blocked = cells
        .iter()
        .filter(|cell| cell["status"] == "BLOCKED")
        .count();
    serde_json::json!({
        "schema_version": 1,
        "inventory_fingerprint": inventory.fingerprint,
        "unsupported_policy": match unsupported_policy {
            UnsupportedSourcePolicy::Fail => "fail",
            UnsupportedSourcePolicy::Partial => "partial",
            UnsupportedSourcePolicy::Exclude => "exclude",
        },
        "selected_languages": selection.languages,
        "selected_components": selection.components,
        "outputs": outputs.iter().map(|o| &o.id).collect::<Vec<_>>(),
        "cells": cells,
        "blocked_cells": blocked,
        "allows_full_conversion": blocked == 0,
        "frontend_catalog": descriptor_catalog()["frontends"],
    })
}

/// Preflight decision for a conversion request: fail-closed by default,
/// explicit partial/exclude modes reported honestly.
pub fn preflight_decision(
    matrix: &serde_json::Value,
    policy: UnsupportedSourcePolicy,
) -> Result<serde_json::Value, String> {
    let blocked = matrix["blocked_cells"].as_u64().unwrap_or(0);
    match policy {
        UnsupportedSourcePolicy::Fail if blocked > 0 => Err(format!(
            "preflight refused: {blocked} incompatible source/target cell(s); choose supported pairs or an explicit partial/exclude policy"
        )),
        UnsupportedSourcePolicy::Partial if blocked > 0 => Ok(serde_json::json!({
            "status": "partial-allowed",
            "blocked_cells": blocked,
            "warning": "blocked source groups must be explicitly reported as unhandled in the output manifest"
        })),
        UnsupportedSourcePolicy::Exclude if blocked > 0 => Ok(serde_json::json!({
            "status": "excluded",
            "blocked_cells": blocked,
            "warning": "incompatible source groups are excluded from conversion and must be listed in diagnostics"
        })),
        _ => Ok(serde_json::json!({
            "status": "compatible",
            "blocked_cells": 0
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use universal_project::{
        EncodingStatus, LanguageGroup, ProjectGraph, ProjectRoot, SourceComponent, SourceFileKind,
        SourceFileRecord,
    };

    fn output(id: &str, language: &str, framework: &str, directory: &str) -> OutputSpec {
        OutputSpec {
            id: id.to_string(),
            language: language.to_string(),
            framework: Some(framework.to_string()),
            platform: None,
            profile: None,
            directory: directory.to_string(),
            options: Default::default(),
        }
    }

    fn file(id: &str, path: &str, language: &str) -> SourceFileRecord {
        SourceFileRecord {
            id: id.to_string(),
            relative_path: path.to_string(),
            language: Some(language.to_string()),
            component_id: Some("root".to_string()),
            group_id: Some(format!("group:{language}")),
            kind: SourceFileKind::SupportedSource,
            size_bytes: 10,
            content_digest: None,
            encoding_status: EncodingStatus::Utf8,
            classification_evidence: Vec::new(),
            translatable: true,
        }
    }

    fn inventory() -> ProjectSourceInventory {
        ProjectSourceInventory {
            schema_version: 1,
            project_root: ProjectRoot {
                path: "C:/tmp/matrix-project".to_string(),
                name: "matrix-project".to_string(),
            },
            components: vec![SourceComponent {
                id: "root".to_string(),
                name: "root".to_string(),
                kind: "repository".to_string(),
                root: String::new(),
                parent_id: None,
                workspace_member: false,
                language_groups: vec![
                    "group:typescript".into(),
                    "group:python".into(),
                    "group:css".into(),
                ],
                manifest_evidence: Vec::new(),
                dependencies: Vec::new(),
            }],
            language_groups: vec![
                ("typescript", "group:typescript"),
                ("python", "group:python"),
                ("css", "group:css"),
            ]
            .into_iter()
            .map(|(language, id)| LanguageGroup {
                id: id.to_string(),
                language: language.to_string(),
                semantic_profile: String::new(),
                files: Vec::new(),
                component_ids: vec!["root".to_string()],
                frontend_status: "PARTIAL".to_string(),
                manifest_roots: Vec::new(),
            })
            .collect(),
            files: vec![
                file("file:src/app.ts", "src/app.ts", "typescript"),
                file("file:src/models.py", "src/models.py", "python"),
                file("file:src/Legacy.css", "src/Legacy.css", "css"),
            ],
            project_graph: ProjectGraph::default(),
            dependencies: Vec::new(),
            contracts: Vec::new(),
            diagnostics: Vec::new(),
            fingerprint: "deadbeef".to_string(),
        }
    }

    fn selection_for(files: &[&str], languages: &[&str]) -> SelectionResolution {
        SelectionResolution {
            selected_files: files.iter().map(|value| value.to_string()).collect(),
            selected_paths: Vec::new(),
            language_groups: languages
                .iter()
                .map(|value| format!("group:{value}"))
                .collect(),
            languages: languages.iter().map(|value| value.to_string()).collect(),
            components: vec!["root".to_string()],
        }
    }

    #[test]
    fn matrix_marks_tested_pairs_partial_and_unknown_languages_blocked() {
        let inventory = inventory();
        let selection = selection_for(
            &[
                "file:src/app.ts",
                "file:src/models.py",
                "file:src/Legacy.css",
            ],
            &["typescript", "python", "css"],
        );
        let outputs = vec![
            output("python", "python", "dataclasses", "python"),
            output("rust", "rust", "module", "rust"),
        ];
        let matrix = compatibility_matrix(
            &inventory,
            &selection,
            &outputs,
            UnsupportedSourcePolicy::Fail,
        );
        assert_eq!(matrix["blocked_cells"], 2); // css x2 (no wired frontend)
        assert_eq!(matrix["allows_full_conversion"], false);
        let cells = matrix["cells"].as_array().unwrap();
        assert_eq!(cells.len(), 6);
        assert!(cells
            .iter()
            .any(|cell| cell["source_language"] == "typescript"
                && cell["target_id"] == "rust-module"
                && cell["status"] == "PARTIAL"
                && cell["tested_pair"] == true));
        assert!(cells.iter().any(|cell| cell["source_language"] == "css"
            && cell["status"] == "BLOCKED"
            && cell["tested_pair"] == false));
        assert!(preflight_decision(&matrix, UnsupportedSourcePolicy::Fail).is_err());
        let partial = preflight_decision(&matrix, UnsupportedSourcePolicy::Partial).unwrap();
        assert_eq!(partial["status"], "partial-allowed");
    }

    #[test]
    fn output_target_id_matches_registry_ids() {
        assert_eq!(
            output_target_id(&output("py", "python", "dataclasses", "python")),
            "python-dataclasses-module"
        );
        assert_eq!(
            output_target_id(&output("rs", "rust", "module", "rust")),
            "rust-module"
        );
        assert_eq!(
            output_target_id(&output("go", "go", "module", "go")),
            "go-module"
        );
        assert!(pair_is_tested("typescript", "go-module"));
        assert!(pair_is_tested("csharp", "rust-module"));
        assert!(pair_is_tested("kotlin", "rust-module"));
        assert!(pair_is_tested("dart", "rust-module"));
        assert!(pair_is_tested("swift", "rust-module"));
        assert!(pair_is_tested("scala", "rust-module"));
        assert!(pair_is_tested("zig", "rust-module"));
        assert!(pair_is_tested("php", "rust-module"));
        assert!(pair_is_tested("vbnet", "rust-module"));
        assert!(pair_is_tested("objective-c", "rust-module"));
        // Exercised end to end by apps/universal-cli/tests/rust_frontend.rs
        // against rustc (oracle), Python, Rust and Go on this toolchain.
        assert!(pair_is_tested("rust", "python-dataclasses-module"));
        assert!(pair_is_tested("rust", "rust-module"));
        assert!(pair_is_tested("rust", "go-module"));
    }

    #[test]
    fn compatible_selection_allows_full_conversion() {
        let inventory = inventory();
        let selection = selection_for(&["file:src/app.ts"], &["typescript"]);
        let outputs = vec![output("rust", "rust", "module", "rust")];
        let matrix = compatibility_matrix(
            &inventory,
            &selection,
            &outputs,
            UnsupportedSourcePolicy::Fail,
        );
        assert_eq!(matrix["blocked_cells"], 0);
        assert_eq!(matrix["allows_full_conversion"], true);
        assert_eq!(
            preflight_decision(&matrix, UnsupportedSourcePolicy::Fail).unwrap()["status"],
            "compatible"
        );
    }
}
