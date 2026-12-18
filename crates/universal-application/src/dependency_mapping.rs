//! Explicit cross-ecosystem dependency mapping.
//!
//! Every row states its equivalence class. A dependency is never silently
//! substituted: unmapped dependencies are reported as `manual`, and packages
//! with no faithful equivalent are reported as `unsupported` with a reason.

pub use universal_core::DependencyMapping;
use universal_core::{Diagnostic, Severity};

pub const BUILTIN_MAPPING_PROVENANCE: &str = "builtin";

fn builtin_mapping(
    source_ecosystem: &str,
    source: &str,
    target_ecosystem: &str,
    target: Option<&str>,
    resolution: &str,
    note: &str,
) -> DependencyMapping {
    let status = match resolution {
        "direct" => "exact",
        "adapter" => "compatible",
        "manual" => "partial",
        _ => "unavailable",
    };
    DependencyMapping {
        source_ecosystem: source_ecosystem.to_string(),
        source: source.to_string(),
        source_version: None,
        target_ecosystem: target_ecosystem.to_string(),
        target: target.map(str::to_string),
        target_version: None,
        resolution: resolution.to_string(),
        status: status.to_string(),
        note: note.to_string(),
        provenance: BUILTIN_MAPPING_PROVENANCE.to_string(),
    }
}

struct MappingRow {
    source_ecosystem: &'static str,
    source: &'static str,
    target_ecosystem: &'static str,
    target: Option<&'static str>,
    resolution: &'static str,
    note: &'static str,
}

const MAPPINGS: &[MappingRow] = &[
    MappingRow {
        source_ecosystem: "npm",
        source: "express",
        target_ecosystem: "pip",
        target: Some("fastapi"),
        resolution: "adapter",
        note:
            "HTTP routing maps to FastAPI decorators; middleware and error semantics need review.",
    },
    MappingRow {
        source_ecosystem: "npm",
        source: "fastify",
        target_ecosystem: "pip",
        target: Some("fastapi"),
        resolution: "adapter",
        note: "HTTP routing maps to FastAPI; plugin behavior needs review.",
    },
    MappingRow {
        source_ecosystem: "npm",
        source: "zod",
        target_ecosystem: "pip",
        target: Some("pydantic"),
        resolution: "adapter",
        note: "Schema validation maps to Pydantic models; refinements need review.",
    },
    MappingRow {
        source_ecosystem: "npm",
        source: "axios",
        target_ecosystem: "pip",
        target: Some("httpx"),
        resolution: "adapter",
        note: "HTTP client calls map to httpx; interceptors need review.",
    },
    MappingRow {
        source_ecosystem: "npm",
        source: "jest",
        target_ecosystem: "pip",
        target: Some("pytest"),
        resolution: "adapter",
        note: "Test runner maps to pytest; mocks and snapshots need review.",
    },
    MappingRow {
        source_ecosystem: "npm",
        source: "react",
        target_ecosystem: "pip",
        target: None,
        resolution: "unsupported",
        note: "There is no equivalent server-side Python UI framework.",
    },
    MappingRow {
        source_ecosystem: "npm",
        source: "lodash",
        target_ecosystem: "pip",
        target: None,
        resolution: "manual",
        note: "Utility functions must be reviewed individually.",
    },
    MappingRow {
        source_ecosystem: "npm",
        source: "express",
        target_ecosystem: "cargo",
        target: Some("axum"),
        resolution: "adapter",
        note: "HTTP routing maps to axum; middleware needs review.",
    },
    MappingRow {
        source_ecosystem: "npm",
        source: "zod",
        target_ecosystem: "cargo",
        target: Some("serde"),
        resolution: "adapter",
        note: "Schema validation maps to serde types; runtime validation needs a crate choice.",
    },
    MappingRow {
        source_ecosystem: "npm",
        source: "axios",
        target_ecosystem: "cargo",
        target: Some("reqwest"),
        resolution: "adapter",
        note: "HTTP client calls map to reqwest.",
    },
    MappingRow {
        source_ecosystem: "npm",
        source: "react",
        target_ecosystem: "cargo",
        target: None,
        resolution: "unsupported",
        note: "There is no equivalent Rust UI framework in this compiler.",
    },
    MappingRow {
        source_ecosystem: "pip",
        source: "fastapi",
        target_ecosystem: "cargo",
        target: Some("axum"),
        resolution: "adapter",
        note: "HTTP routing maps to axum; dependency injection needs review.",
    },
    MappingRow {
        source_ecosystem: "pip",
        source: "pydantic",
        target_ecosystem: "cargo",
        target: Some("serde"),
        resolution: "adapter",
        note: "Models map to serde types; runtime validation needs a crate choice.",
    },
    MappingRow {
        source_ecosystem: "cargo",
        source: "serde",
        target_ecosystem: "pip",
        target: Some("pydantic"),
        resolution: "adapter",
        note: "Serializable models map to Pydantic models; derive behavior needs review.",
    },
    MappingRow {
        source_ecosystem: "cargo",
        source: "axum",
        target_ecosystem: "pip",
        target: Some("fastapi"),
        resolution: "adapter",
        note: "HTTP routing maps to FastAPI; extractors need review.",
    },
];

/// Map dependencies from one ecosystem to another.
///
/// Identical ecosystems resolve directly. Every other dependency either
/// matches a documented row or is reported as `manual` so nothing is silently
/// substituted.
pub fn map_dependencies(
    dependencies: &[String],
    source_ecosystem: &str,
    target_ecosystem: &str,
) -> Vec<DependencyMapping> {
    let mut mappings = dependencies
        .iter()
        .map(|dependency| {
            if source_ecosystem == target_ecosystem {
                return builtin_mapping(
                    source_ecosystem,
                    dependency,
                    target_ecosystem,
                    Some(dependency),
                    "direct",
                    "Same ecosystem; the dependency is kept as-is.",
                );
            }
            match MAPPINGS.iter().find(|row| {
                row.source_ecosystem == source_ecosystem
                    && row.source == dependency
                    && row.target_ecosystem == target_ecosystem
            }) {
                Some(row) => builtin_mapping(
                    source_ecosystem,
                    dependency,
                    target_ecosystem,
                    row.target,
                    row.resolution,
                    row.note,
                ),
                None => builtin_mapping(
                    source_ecosystem,
                    dependency,
                    target_ecosystem,
                    None,
                    "manual",
                    "No documented mapping; review this dependency manually.",
                ),
            }
        })
        .collect::<Vec<_>>();
    sort_dependency_mappings(&mut mappings);
    mappings
}

pub fn sort_dependency_mappings(mappings: &mut [DependencyMapping]) {
    mappings.sort_by(|left, right| {
        (
            &left.target_ecosystem,
            &left.source_ecosystem,
            &left.source,
            &left.target,
        )
            .cmp(&(
                &right.target_ecosystem,
                &right.source_ecosystem,
                &right.source,
                &right.target,
            ))
    });
}

/// Merge accepted plugin mappings over the built-in table.
///
/// A plugin row replaces the built-in row for the same
/// (source ecosystem, source, target ecosystem) key. A disagreement with a
/// concrete built-in target is surfaced as a warning instead of being applied
/// silently; the plugin row wins deterministically because it is an explicit
/// proposal from an installed, validated plugin.
pub fn merge_dependency_mappings(
    base: &mut Vec<DependencyMapping>,
    plugin_mappings: Vec<DependencyMapping>,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for mapping in plugin_mappings {
        let key_matches = |candidate: &DependencyMapping| {
            candidate.source_ecosystem == mapping.source_ecosystem
                && candidate.source == mapping.source
                && candidate.target_ecosystem == mapping.target_ecosystem
        };
        if let Some(existing) = base.iter_mut().find(|candidate| key_matches(candidate)) {
            if existing.target.is_some()
                && mapping.target.is_some()
                && existing.target != mapping.target
            {
                diagnostics.push(Diagnostic {
                    code: "dependency-mapping-conflict".to_string(),
                    severity: Severity::Warning,
                    stage: "dependency-resolution".to_string(),
                    message: format!(
                        "Dependency `{}` maps to `{}` in the built-in table but `{}` according to `{}`; the validated plugin proposal is used.",
                        mapping.source,
                        existing.target.as_deref().unwrap_or("-"),
                        mapping.target.as_deref().unwrap_or("-"),
                        mapping.provenance
                    ),
                    remediation: Some(
                        "Review the plugin mapping before integrating the generated project."
                            .to_string(),
                    ),
                });
            }
            *existing = mapping;
        } else {
            base.push(mapping);
        }
    }
    sort_dependency_mappings(base);
    diagnostics
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_known_dependencies_explicitly_and_never_invents_equivalents() {
        let mappings = map_dependencies(
            &[
                "express".to_string(),
                "react".to_string(),
                "unknown-package".to_string(),
            ],
            "npm",
            "pip",
        );

        let express = mappings
            .iter()
            .find(|item| item.source == "express")
            .unwrap();
        assert_eq!(express.target.as_deref(), Some("fastapi"));
        assert_eq!(express.resolution, "adapter");
        let react = mappings.iter().find(|item| item.source == "react").unwrap();
        assert_eq!(react.target, None);
        assert_eq!(react.resolution, "unsupported");
        let unknown = mappings
            .iter()
            .find(|item| item.source == "unknown-package")
            .unwrap();
        assert_eq!(unknown.target, None);
        assert_eq!(unknown.resolution, "manual");
    }

    #[test]
    fn same_ecosystem_dependencies_are_direct() {
        let mappings = map_dependencies(&["serde".to_string()], "cargo", "cargo");
        assert_eq!(mappings[0].resolution, "direct");
        assert_eq!(mappings[0].target.as_deref(), Some("serde"));
    }
}
