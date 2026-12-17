//! Explicit cross-ecosystem dependency mapping.
//!
//! Every row states its equivalence class. A dependency is never silently
//! substituted: unmapped dependencies are reported as `manual`, and packages
//! with no faithful equivalent are reported as `unsupported` with a reason.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DependencyMapping {
    pub source_ecosystem: String,
    pub source: String,
    pub target_ecosystem: String,
    pub target: Option<String>,
    /// One of direct, adapter, manual, or unsupported.
    pub resolution: String,
    pub note: String,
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
                return DependencyMapping {
                    source_ecosystem: source_ecosystem.to_string(),
                    source: dependency.clone(),
                    target_ecosystem: target_ecosystem.to_string(),
                    target: Some(dependency.clone()),
                    resolution: "direct".to_string(),
                    note: "Same ecosystem; the dependency is kept as-is.".to_string(),
                };
            }
            match MAPPINGS.iter().find(|row| {
                row.source_ecosystem == source_ecosystem
                    && row.source == dependency
                    && row.target_ecosystem == target_ecosystem
            }) {
                Some(row) => DependencyMapping {
                    source_ecosystem: source_ecosystem.to_string(),
                    source: dependency.clone(),
                    target_ecosystem: target_ecosystem.to_string(),
                    target: row.target.map(str::to_string),
                    resolution: row.resolution.to_string(),
                    note: row.note.to_string(),
                },
                None => DependencyMapping {
                    source_ecosystem: source_ecosystem.to_string(),
                    source: dependency.clone(),
                    target_ecosystem: target_ecosystem.to_string(),
                    target: None,
                    resolution: "manual".to_string(),
                    note: "No documented mapping; review this dependency manually.".to_string(),
                },
            }
        })
        .collect::<Vec<_>>();
    mappings.sort_by(|left, right| left.source.cmp(&right.source));
    mappings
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
