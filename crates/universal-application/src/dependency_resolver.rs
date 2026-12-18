//! Dependency-resolver plugin contract and host-side validation.
//!
//! A resolver receives bounded project dependency metadata and returns
//! structured mapping proposals. Plugin output is untrusted: the host checks
//! the protocol version, ecosystems, package identities, versions, duplicates
//! and reference integrity before a proposal can reach a plan or report.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use universal_core::{DependencyMapping, Diagnostic, ProjectAnalysis, Severity};

use crate::{map_dependencies, merge_dependency_mappings, ApplicationError};

pub const DEPENDENCY_RESOLVER_PROTOCOL_VERSION: u32 = 1;
pub const MAX_RESOLVER_DEPENDENCIES: usize = 512;
pub const MAX_RESOLVER_MAPPINGS: usize = 512;
pub const MAX_PACKAGE_IDENTITY_CHARS: usize = 214;
pub const MAX_VERSION_CHARS: usize = 128;
pub const MAX_RATIONALE_CHARS: usize = 1024;

/// One bounded source dependency description sent to a resolver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceDependency {
    pub ecosystem: String,
    pub name: String,
    pub version: Option<String>,
    pub manifest: Option<String>,
}

/// Versioned request sent to a dependency-resolver plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DependencyResolutionRequest {
    pub protocol_version: u32,
    pub source_ecosystem: String,
    pub target_ecosystem: String,
    pub dependencies: Vec<SourceDependency>,
}

/// External dependency resolver invoked by the conversion planner.
///
/// Implementations live outside the compiler core (the CLI implements this
/// with the process-isolated plugin runtime). `resolve` returns the raw JSON
/// result so the host can validate it strictly before use.
pub trait ExternalDependencyResolver {
    fn id(&self) -> &str;
    fn version(&self) -> &str;
    fn resolve(&self, request: &DependencyResolutionRequest) -> Result<serde_json::Value, String>;
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolverResponse {
    protocol_version: u32,
    plugin: ResolverIdentity,
    #[serde(default)]
    mappings: Vec<ResolverMapping>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolverIdentity {
    id: String,
    version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolverMapping {
    source_ecosystem: String,
    source: String,
    #[serde(default)]
    source_version: Option<String>,
    target_ecosystem: String,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    target_version: Option<String>,
    status: String,
    #[serde(default)]
    rationale: Option<String>,
}

/// Accepted resolver output after host validation, plus host diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DependencyResolutionReport {
    pub resolver: Option<String>,
    pub mappings: Vec<DependencyMapping>,
    pub diagnostics: Vec<Diagnostic>,
}

fn validate_identity(value: &str, field: &str) -> Result<(), ApplicationError> {
    if value.is_empty()
        || value.len() > MAX_PACKAGE_IDENTITY_CHARS
        || !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'@' | b'/')
        })
    {
        return Err(ApplicationError::Unsupported(format!(
            "dependency resolver returned an invalid {field}: {value:?}"
        )));
    }
    Ok(())
}

fn validate_version(value: &str) -> Result<(), ApplicationError> {
    if value.is_empty()
        || value.len() > MAX_VERSION_CHARS
        || !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'.' | b'-'
                        | b'+'
                        | b'^'
                        | b'~'
                        | b'*'
                        | b'<'
                        | b'>'
                        | b'='
                        | b'|'
                        | b','
                        | b' '
                )
        })
    {
        return Err(ApplicationError::Unsupported(format!(
            "dependency resolver returned an invalid version constraint: {value:?}"
        )));
    }
    Ok(())
}

fn validate_rationale(value: &str) -> Result<(), ApplicationError> {
    if value.chars().count() > MAX_RATIONALE_CHARS || value.chars().any(char::is_control) {
        return Err(ApplicationError::Unsupported(
            "dependency resolver returned an oversized or unsafe rationale".to_string(),
        ));
    }
    Ok(())
}

/// Validate a raw resolver response against the request that produced it.
///
/// Every accepted mapping is normalized, provenance is assigned by the host
/// from the installed plugin identity, and mappings are sorted deterministically.
pub fn validate_dependency_resolution(
    value: &serde_json::Value,
    request: &DependencyResolutionRequest,
    resolver_id: &str,
    resolver_version: &str,
) -> Result<DependencyResolutionReport, ApplicationError> {
    let response: ResolverResponse = serde_json::from_value(value.clone()).map_err(|error| {
        ApplicationError::Unsupported(format!(
            "dependency resolver returned a malformed response: {error}"
        ))
    })?;
    if response.protocol_version != DEPENDENCY_RESOLVER_PROTOCOL_VERSION {
        return Err(ApplicationError::Unsupported(format!(
            "dependency resolver protocol version {} is not supported (expected {DEPENDENCY_RESOLVER_PROTOCOL_VERSION})",
            response.protocol_version
        )));
    }
    validate_identity(&response.plugin.id, "plugin id")?;
    if response.plugin.version.is_empty()
        || response.plugin.version.len() > MAX_VERSION_CHARS
        || response.plugin.version.chars().any(char::is_control)
    {
        return Err(ApplicationError::Unsupported(
            "dependency resolver returned an invalid plugin version".to_string(),
        ));
    }
    if response.mappings.len() > MAX_RESOLVER_MAPPINGS {
        return Err(ApplicationError::Unsupported(format!(
            "dependency resolver returned more than {MAX_RESOLVER_MAPPINGS} mappings"
        )));
    }

    let requested = request
        .dependencies
        .iter()
        .map(|dependency| dependency.name.as_str())
        .collect::<BTreeSet<_>>();
    let provenance = format!("{resolver_id}@{resolver_version}");
    let mut seen = BTreeSet::new();
    let mut mappings = Vec::with_capacity(response.mappings.len());
    for mapping in response.mappings {
        if mapping.source_ecosystem != request.source_ecosystem {
            return Err(ApplicationError::Unsupported(format!(
                "dependency resolver reported source ecosystem `{}` for a `{}` request",
                mapping.source_ecosystem, request.source_ecosystem
            )));
        }
        if mapping.target_ecosystem != request.target_ecosystem {
            return Err(ApplicationError::Unsupported(format!(
                "dependency resolver reported target ecosystem `{}` for a `{}` request",
                mapping.target_ecosystem, request.target_ecosystem
            )));
        }
        if !requested.contains(mapping.source.as_str()) {
            return Err(ApplicationError::Unsupported(format!(
                "dependency resolver reported unknown source dependency `{}`",
                mapping.source
            )));
        }
        if !seen.insert(mapping.source.clone()) {
            return Err(ApplicationError::Unsupported(format!(
                "dependency resolver reported duplicate mappings for `{}`",
                mapping.source
            )));
        }
        validate_identity(&mapping.source, "source package")?;
        if let Some(version) = &mapping.source_version {
            validate_version(version)?;
        }
        if let Some(version) = &mapping.target_version {
            validate_version(version)?;
        }
        if let Some(rationale) = &mapping.rationale {
            validate_rationale(rationale)?;
        }
        if !matches!(
            mapping.status.as_str(),
            "exact" | "compatible" | "partial" | "unavailable" | "unsupported"
        ) {
            return Err(ApplicationError::Unsupported(format!(
                "dependency resolver reported unknown status `{}` for `{}`",
                mapping.status, mapping.source
            )));
        }
        let target = mapping.target.filter(|target| !target.is_empty());
        if let Some(target) = &target {
            validate_identity(target, "target package")?;
        }
        if matches!(mapping.status.as_str(), "exact" | "compatible" | "partial") && target.is_none()
        {
            return Err(ApplicationError::Unsupported(format!(
                "dependency resolver reported status `{}` without a target package for `{}`",
                mapping.status, mapping.source
            )));
        }
        let resolution = match mapping.status.as_str() {
            "exact" => "direct",
            "compatible" => "adapter",
            "partial" => "manual",
            _ => "unsupported",
        };
        mappings.push(DependencyMapping {
            source_ecosystem: mapping.source_ecosystem,
            source: mapping.source,
            source_version: mapping.source_version,
            target_ecosystem: mapping.target_ecosystem,
            target,
            target_version: mapping.target_version,
            resolution: resolution.to_string(),
            status: mapping.status,
            note: mapping.rationale.unwrap_or_else(|| {
                "Mapping proposed by an installed dependency resolver.".to_string()
            }),
            provenance: provenance.clone(),
        });
    }
    crate::sort_dependency_mappings(&mut mappings);

    let mut diagnostics = Vec::new();
    for mapping in &mappings {
        if mapping.status == "unavailable" || mapping.status == "unsupported" {
            diagnostics.push(Diagnostic {
                code: "dependency-unavailable".to_string(),
                severity: Severity::Warning,
                stage: "dependency-resolution".to_string(),
                message: format!(
                    "No usable {} target for `{}`: {}",
                    mapping.target_ecosystem, mapping.source, mapping.note
                ),
                remediation: Some(
                    "Replace or remove the dependency, or supply a manual mapping.".to_string(),
                ),
            });
        }
    }

    Ok(DependencyResolutionReport {
        resolver: Some(provenance),
        mappings,
        diagnostics,
    })
}

/// Infer the source package ecosystem from project analysis evidence.
pub fn infer_source_ecosystem(analysis: &ProjectAnalysis) -> &'static str {
    if analysis.languages.iter().any(|language| {
        matches!(
            language.name.as_str(),
            "TypeScript" | "JavaScript/TypeScript" | "JavaScript"
        )
    }) {
        "npm"
    } else if analysis
        .languages
        .iter()
        .any(|language| language.name == "Rust")
    {
        "cargo"
    } else if analysis
        .languages
        .iter()
        .any(|language| language.name == "Python")
    {
        "pip"
    } else {
        "npm"
    }
}

/// Target package ecosystem for one conversion target language.
pub fn target_ecosystem(language: &str) -> Option<&'static str> {
    if language.eq_ignore_ascii_case("python") {
        Some("pip")
    } else if language.eq_ignore_ascii_case("rust") {
        Some("cargo")
    } else {
        None
    }
}

/// Distinct target ecosystems in deterministic order for a spec.
pub fn target_ecosystems(spec: &universal_core::ArchitectureSpec) -> Vec<&'static str> {
    let mut ecosystems = BTreeSet::new();
    for target in spec.targets.values() {
        if let Some(ecosystem) = target_ecosystem(&target.language) {
            ecosystems.insert(ecosystem);
        }
    }
    ecosystems.into_iter().collect()
}

/// Build the bounded resolver request for one target ecosystem.
pub fn resolver_request(
    analysis: &ProjectAnalysis,
    source_ecosystem: &str,
    target_ecosystem: &str,
) -> Result<DependencyResolutionRequest, ApplicationError> {
    if analysis.dependencies.len() > MAX_RESOLVER_DEPENDENCIES {
        return Err(ApplicationError::Unsupported(format!(
            "project has more than {MAX_RESOLVER_DEPENDENCIES} dependencies; dependency resolution is bounded"
        )));
    }
    let mut dependencies = analysis
        .dependencies
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|name| SourceDependency {
            ecosystem: source_ecosystem.to_string(),
            name,
            version: None,
            manifest: None,
        })
        .collect::<Vec<_>>();
    dependencies.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(DependencyResolutionRequest {
        protocol_version: DEPENDENCY_RESOLVER_PROTOCOL_VERSION,
        source_ecosystem: source_ecosystem.to_string(),
        target_ecosystem: target_ecosystem.to_string(),
        dependencies,
    })
}

/// Resolve project dependencies for every target ecosystem through a plugin.
///
/// Built-in mappings remain the base layer. Accepted plugin rows are merged with
/// conflict diagnostics, and the combined result is deterministic for identical
/// input and plugin versions.
pub fn resolve_project_dependencies(
    resolver: &dyn ExternalDependencyResolver,
    analysis: &ProjectAnalysis,
    target_ecosystems: &[&str],
) -> Result<DependencyResolutionReport, ApplicationError> {
    let source_ecosystem = infer_source_ecosystem(analysis);
    let mut combined = DependencyResolutionReport {
        resolver: Some(format!("{}@{}", resolver.id(), resolver.version())),
        mappings: Vec::new(),
        diagnostics: Vec::new(),
    };
    for target in target_ecosystems {
        let request = resolver_request(analysis, source_ecosystem, target)?;
        if request.dependencies.is_empty() {
            continue;
        }
        let raw = resolver
            .resolve(&request)
            .map_err(ApplicationError::Unsupported)?;
        let report =
            validate_dependency_resolution(&raw, &request, resolver.id(), resolver.version())?;
        let mut base = map_dependencies(&analysis.dependencies, source_ecosystem, target);
        combined
            .diagnostics
            .extend(merge_dependency_mappings(&mut base, report.mappings));
        combined.diagnostics.extend(report.diagnostics);
        combined.mappings.extend(base);
    }
    crate::sort_dependency_mappings(&mut combined.mappings);
    Ok(combined)
}

#[cfg(test)]
mod tests {
    use super::*;
    use universal_core::Technology;

    fn analysis(dependencies: &[&str]) -> ProjectAnalysis {
        ProjectAnalysis {
            schema_version: 1,
            root: "fixture".to_string(),
            languages: vec![Technology {
                name: "TypeScript".to_string(),
                category: "language".to_string(),
                evidence: Vec::new(),
            }],
            frameworks: Vec::new(),
            build_tools: Vec::new(),
            dependencies: dependencies.iter().map(|item| item.to_string()).collect(),
            ignored_directories: Vec::new(),
            files_scanned: 1,
            candidate_projects: Vec::new(),
            workspace_manifests: Vec::new(),
            workspace_members: Vec::new(),
            local_dependency_edges: Vec::new(),
        }
    }

    fn request(dependencies: &[&str]) -> DependencyResolutionRequest {
        resolver_request(&analysis(dependencies), "npm", "pip").unwrap()
    }

    fn valid_mapping(source: &str, target: &str) -> serde_json::Value {
        serde_json::json!({
            "source_ecosystem": "npm",
            "source": source,
            "target_ecosystem": "pip",
            "target": target,
            "status": "compatible",
            "rationale": "fixture mapping"
        })
    }

    fn response(mappings: Vec<serde_json::Value>) -> serde_json::Value {
        serde_json::json!({
            "protocol_version": 1,
            "plugin": {"id": "fixture-resolver", "version": "0.1.0"},
            "mappings": mappings
        })
    }

    struct FakeResolver {
        response: Result<serde_json::Value, String>,
    }

    impl ExternalDependencyResolver for FakeResolver {
        fn id(&self) -> &str {
            "fixture-resolver"
        }
        fn version(&self) -> &str {
            "0.1.0"
        }
        fn resolve(
            &self,
            _request: &DependencyResolutionRequest,
        ) -> Result<serde_json::Value, String> {
            self.response.clone()
        }
    }

    #[test]
    fn accepts_valid_mappings_with_host_provenance_and_deterministic_order() {
        let report = validate_dependency_resolution(
            &response(vec![valid_mapping("express", "fixture-fastapi")]),
            &request(&["express"]),
            "fixture-resolver",
            "0.1.0",
        )
        .unwrap();
        assert_eq!(report.mappings.len(), 1);
        assert_eq!(
            report.mappings[0].target.as_deref(),
            Some("fixture-fastapi")
        );
        assert_eq!(report.mappings[0].status, "compatible");
        assert_eq!(report.mappings[0].provenance, "fixture-resolver@0.1.0");
        assert_eq!(report.resolver.as_deref(), Some("fixture-resolver@0.1.0"));
    }

    #[test]
    fn rejects_malformed_response_and_unsupported_protocol_versions() {
        let malformed = serde_json::json!({"protocol_version": 1, "plugin": {"id": "x"}});
        let error = validate_dependency_resolution(
            &malformed,
            &request(&["express"]),
            "fixture-resolver",
            "0.1.0",
        )
        .unwrap_err();
        assert!(matches!(error, ApplicationError::Unsupported(_)), "{error}");

        let mut wrong = response(vec![valid_mapping("express", "fixture-fastapi")]);
        wrong["protocol_version"] = serde_json::json!(99);
        let error =
            validate_dependency_resolution(&wrong, &request(&["express"]), "r", "1").unwrap_err();
        assert!(error.to_string().contains("protocol version"), "{error}");
    }

    #[test]
    fn rejects_duplicate_unknown_and_ecosystem_mismatched_mappings() {
        let duplicate = response(vec![
            valid_mapping("express", "a"),
            valid_mapping("express", "b"),
        ]);
        let error = validate_dependency_resolution(
            &duplicate,
            &request(&["express"]),
            "fixture-resolver",
            "0.1.0",
        )
        .unwrap_err();
        assert!(error.to_string().contains("duplicate"), "{error}");

        let unknown = response(vec![valid_mapping("not-requested", "a")]);
        let error = validate_dependency_resolution(
            &unknown,
            &request(&["express"]),
            "fixture-resolver",
            "0.1.0",
        )
        .unwrap_err();
        assert!(error.to_string().contains("unknown source"), "{error}");

        let mut wrong_ecosystem = valid_mapping("express", "a");
        wrong_ecosystem["target_ecosystem"] = serde_json::json!("cargo");
        let error = validate_dependency_resolution(
            &response(vec![wrong_ecosystem]),
            &request(&["express"]),
            "fixture-resolver",
            "0.1.0",
        )
        .unwrap_err();
        assert!(error.to_string().contains("target ecosystem"), "{error}");
    }

    #[test]
    fn rejects_invalid_status_target_and_version_constraints() {
        let mut bad_status = valid_mapping("express", "a");
        bad_status["status"] = serde_json::json!("definitely-valid");
        assert!(validate_dependency_resolution(
            &response(vec![bad_status]),
            &request(&["express"]),
            "r",
            "1"
        )
        .is_err());

        let mut missing_target = valid_mapping("express", "a");
        missing_target["target"] = serde_json::json!(null);
        assert!(validate_dependency_resolution(
            &response(vec![missing_target]),
            &request(&["express"]),
            "r",
            "1"
        )
        .is_err());

        let mut bad_version = valid_mapping("express", "a");
        bad_version["target_version"] = serde_json::json!("1.0\n2.0");
        assert!(validate_dependency_resolution(
            &response(vec![bad_version]),
            &request(&["express"]),
            "r",
            "1"
        )
        .is_err());
    }

    #[test]
    fn rejects_mapping_lists_above_the_host_bound() {
        let dependencies = (0..MAX_RESOLVER_DEPENDENCIES)
            .map(|index| format!("package-{index}"))
            .collect::<Vec<_>>();
        let request = request(&dependencies.iter().map(String::as_str).collect::<Vec<_>>());
        let mut mappings = dependencies
            .iter()
            .map(|dependency| valid_mapping(dependency, "target"))
            .collect::<Vec<_>>();
        mappings.push(valid_mapping("package-0", "target"));
        let error = validate_dependency_resolution(
            &response(mappings),
            &request,
            "fixture-resolver",
            "0.1.0",
        )
        .unwrap_err();
        assert!(error.to_string().contains("more than"), "{error}");
    }

    #[test]
    fn merges_plugin_mappings_and_surfaces_builtin_conflicts() {
        let resolver = FakeResolver {
            response: Ok(response(vec![valid_mapping("express", "fixture-fastapi")])),
        };
        let report =
            resolve_project_dependencies(&resolver, &analysis(&["express"]), &["pip"]).unwrap();
        let express = report
            .mappings
            .iter()
            .find(|mapping| mapping.source == "express")
            .unwrap();
        assert_eq!(express.target.as_deref(), Some("fixture-fastapi"));
        assert_eq!(express.provenance, "fixture-resolver@0.1.0");
        assert!(report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "dependency-mapping-conflict"));
    }

    #[test]
    fn resolver_failure_and_unavailable_targets_are_reported() {
        let failing = FakeResolver {
            response: Err("plugin timed out".to_string()),
        };
        let error =
            resolve_project_dependencies(&failing, &analysis(&["express"]), &["pip"]).unwrap_err();
        assert!(error.to_string().contains("timed out"), "{error}");

        let unavailable = FakeResolver {
            response: Ok(response(vec![serde_json::json!({
                "source_ecosystem": "npm",
                "source": "express",
                "target_ecosystem": "pip",
                "status": "unavailable",
                "rationale": "no equivalent"
            })])),
        };
        let report =
            resolve_project_dependencies(&unavailable, &analysis(&["express"]), &["pip"]).unwrap();
        assert!(report
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "dependency-unavailable"));
    }

    #[test]
    fn request_metadata_is_bounded_sorted_and_complete() {
        let request = request(&["zeta", "alpha", "alpha"]);
        assert_eq!(
            request.protocol_version,
            DEPENDENCY_RESOLVER_PROTOCOL_VERSION
        );
        assert_eq!(request.source_ecosystem, "npm");
        assert_eq!(request.target_ecosystem, "pip");
        assert_eq!(
            request
                .dependencies
                .iter()
                .map(|dependency| dependency.name.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "zeta"]
        );
    }
}
