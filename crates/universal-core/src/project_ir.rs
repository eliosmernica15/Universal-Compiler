//! Versioned, strictly validated project-level IR.
//!
//! [`ProjectIr`] composes language-aware [`SemanticIr`] units without flattening
//! their semantics. Every unit retains its stable language ID, semantic profile,
//! frontend identity, component identity, module identity and source spans.
//! Project-level indexes and graphs reference those units only through stable
//! IDs, so two components declaring the same `User` or `main` symbol are never
//! merged.
//!
//! Schema policy (ADR 0007, section 4): only the current schema version is read;
//! an older stored document is explicitly invalidated (never silently migrated
//! or reinterpreted), and a newer one is rejected.

use crate::{Diagnostic, SemanticIr, SourceSpan, SEMANTIC_IR_SCHEMA_VERSION};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub const PROJECT_IR_SCHEMA_VERSION: u32 = 1;
pub const PROJECT_IR_VERSION: &str = "1.0";
pub const PROJECT_IR_GENERATOR: &str = "universal-frontend-registry";

/// Allowed `(language_id, semantic_profile)` pairs for an IR unit.
///
/// A source language's semantic profile is part of the IR contract: an IR unit
/// cannot claim a language with a profile that was not defined for it.
pub const PROJECT_IR_LANGUAGE_PROFILES: &[(&str, &str)] = &[
    ("typescript", "typescript-semantic-v1"),
    ("javascript", "javascript-jsdoc-v1"),
    ("python", "python-semantic-v1"),
    ("go", "go-semantic-v1"),
    ("java", "java-semantic-v1"),
    ("rust", "rust-semantic-v1"),
    ("c", "c-semantic-v1"),
    ("cpp", "cpp-semantic-v1"),
    ("csharp", "csharp-semantic-v1"),
    ("kotlin", "kotlin-semantic-v1"),
    ("dart", "dart-semantic-v1"),
    ("swift", "swift-semantic-v1"),
    ("scala", "scala-semantic-v1"),
    ("zig", "zig-semantic-v1"),
    ("php", "php-semantic-v1"),
    ("vbnet", "vbnet-semantic-v1"),
    ("objective-c", "objective-c-semantic-v1"),
];

pub const SYMBOL_RESOLUTIONS: &[&str] = &["resolved", "ambiguous", "unresolved"];
pub const SYMBOL_VISIBILITIES: &[&str] = &["public", "internal", "private", "unknown"];
pub const EDGE_PROVENANCE: &[&str] = &[
    "manifest",
    "import",
    "explicit-config",
    "contract",
    "inferred",
];
pub const EDGE_STATUSES: &[&str] = &["resolved", "unresolved", "ambiguous", "external"];
pub const FEATURE_STATUSES: &[&str] = &[
    "IDENTIFIED",
    "PARSED",
    "SEMANTIC",
    "PARTIAL",
    "EXPERIMENTAL",
    "VERIFIED",
    "UNSUPPORTED",
    "BLOCKED",
];

/// A project-relative path using `/` separators, with no traversal or escape.
///
/// `""` is accepted for the repository root (used by component roots), never
/// for a file path.
pub fn is_safe_relative_path(path: &str) -> bool {
    if path.is_empty() || path.len() > 4096 || path.contains('\\') || path.contains('\0') {
        return false;
    }
    if path.starts_with('/') || path.ends_with('/') {
        return false;
    }
    if path
        .as_bytes()
        .get(1)
        .is_some_and(|second| *second == b':' && path.as_bytes()[0].is_ascii_alphabetic())
    {
        return false;
    }
    !path
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
}

/// Canonical project root path (absolute, forward slashes).
fn is_canonical_root(path: &str) -> bool {
    if path.is_empty() || path.len() > 4096 || path.contains('\\') || path.contains('\0') {
        return false;
    }
    let drive = path
        .as_bytes()
        .get(1)
        .is_some_and(|second| *second == b':' && path.as_bytes()[0].is_ascii_alphabetic());
    drive || path.starts_with('/')
}

/// Semantic profile accepted for `language_id`, if any.
pub fn semantic_profile_for(language_id: &str) -> Option<&'static str> {
    PROJECT_IR_LANGUAGE_PROFILES
        .iter()
        .find(|(language, _)| *language == language_id)
        .map(|(_, profile)| *profile)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectIrMetadata {
    pub schema_version: u32,
    pub ir_version: String,
    pub project_name: String,
    /// Canonical absolute path with forward slashes.
    pub project_root: String,
    pub source_fingerprint: String,
    pub generated_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectIrComponent {
    pub id: String,
    pub name: String,
    pub kind: String,
    /// Project-relative component root; empty for the repository root.
    pub root: String,
    pub parent_id: Option<String>,
    pub language_groups: Vec<String>,
}

/// One language/module-level semantic IR unit with its provenance and source files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SemanticIrUnit {
    pub id: String,
    pub language_id: String,
    pub semantic_profile: String,
    pub frontend_id: String,
    pub frontend_version: String,
    pub component_id: String,
    pub group_id: String,
    pub ir: SemanticIr,
    /// Sorted source file IDs (matching [`ProjectSourceMapEntry::source_file_id`]).
    pub source_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectModule {
    pub id: String,
    pub name: String,
    pub component_id: String,
    pub language_id: String,
    pub unit_id: String,
    pub source_file_id: Option<String>,
    pub span: Option<SourceSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSymbol {
    pub id: String,
    pub name: String,
    /// Component-scoped identity; distinct components never share a qualified name.
    pub qualified_name: String,
    pub unit_id: String,
    pub module_id: String,
    pub component_id: String,
    pub language_id: String,
    pub kind: String,
    pub visibility: String,
    pub exported: bool,
    pub span: SourceSpan,
    pub resolution: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SymbolIndex {
    pub symbols: Vec<ProjectSymbol>,
    /// Qualified name to sorted unique symbol IDs; multiple IDs represent
    /// distinct overloads or an explicitly ambiguous name, never a merge.
    pub by_qualified_name: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyEdge {
    pub id: String,
    /// A node ID from [`ProjectDependencyGraph::nodes`].
    pub from: String,
    /// A node ID from [`ProjectDependencyGraph::nodes`].
    pub to: String,
    pub kind: String,
    pub provenance: String,
    pub label: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectDependencyGraph {
    /// Sorted stable IDs of components, modules and referenced contracts.
    pub nodes: Vec<String>,
    pub edges: Vec<DependencyEdge>,
    /// Deterministic strongly connected components (each sorted, length >= 2 or
    /// a self-loop), sorted as a list.
    pub cycles: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalContract {
    pub id: String,
    pub path: String,
    pub kind: String,
    pub title: Option<String>,
    pub version: Option<String>,
    pub confidence: u8,
    pub source_component_id: Option<String>,
    pub migration_status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectResource {
    pub id: String,
    pub path: String,
    pub kind: String,
    pub component_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigReference {
    pub id: String,
    pub path: String,
    pub kind: String,
    pub component_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSourceMapEntry {
    pub source_file_id: String,
    pub relative_path: String,
    pub language_id: Option<String>,
    pub component_id: Option<String>,
    pub group_id: Option<String>,
    pub size_bytes: u64,
    pub content_digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSourceMap {
    pub entries: Vec<ProjectSourceMapEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeatureEvidence {
    pub id: String,
    pub feature: String,
    pub unit_id: Option<String>,
    pub source_file_id: Option<String>,
    pub status: String,
    pub detail: String,
}

/// The complete, validated multi-source project representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectIr {
    pub schema_version: u32,
    pub metadata: ProjectIrMetadata,
    pub components: Vec<ProjectIrComponent>,
    pub language_units: Vec<SemanticIrUnit>,
    pub project_modules: Vec<ProjectModule>,
    pub symbol_index: SymbolIndex,
    pub dependency_graph: ProjectDependencyGraph,
    pub contracts: Vec<ExternalContract>,
    pub resources: Vec<ProjectResource>,
    pub configuration_inventory: Vec<ConfigReference>,
    pub source_map: ProjectSourceMap,
    pub feature_evidence: Vec<FeatureEvidence>,
    pub diagnostics: Vec<Diagnostic>,
}

/// Strict wire mirror used before schema and structural validation.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectIrWire {
    schema_version: u32,
    metadata: ProjectIrMetadata,
    components: Vec<ProjectIrComponent>,
    language_units: Vec<SemanticIrUnit>,
    project_modules: Vec<ProjectModule>,
    symbol_index: SymbolIndex,
    dependency_graph: ProjectDependencyGraph,
    contracts: Vec<ExternalContract>,
    resources: Vec<ProjectResource>,
    configuration_inventory: Vec<ConfigReference>,
    source_map: ProjectSourceMap,
    feature_evidence: Vec<FeatureEvidence>,
    diagnostics: Vec<Diagnostic>,
}

impl From<ProjectIrWire> for ProjectIr {
    fn from(wire: ProjectIrWire) -> Self {
        Self {
            schema_version: wire.schema_version,
            metadata: wire.metadata,
            components: wire.components,
            language_units: wire.language_units,
            project_modules: wire.project_modules,
            symbol_index: wire.symbol_index,
            dependency_graph: wire.dependency_graph,
            contracts: wire.contracts,
            resources: wire.resources,
            configuration_inventory: wire.configuration_inventory,
            source_map: wire.source_map,
            feature_evidence: wire.feature_evidence,
            diagnostics: wire.diagnostics,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectIrDiagnostic {
    pub code: String,
    pub message: String,
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectIrValidation {
    pub diagnostics: Vec<ProjectIrDiagnostic>,
}

impl ProjectIrValidation {
    pub fn is_valid(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

/// Why a stored `ProjectIr` document was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectIrError {
    OutdatedSchema { found: u32, supported: u32 },
    NewerSchema { found: u32, supported: u32 },
    Malformed(String),
    Validation(Vec<ProjectIrDiagnostic>),
}

impl std::fmt::Display for ProjectIrError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OutdatedSchema { found, supported } => write!(
                formatter,
                "stored Project IR schema {found} is outdated (this compiler reads {supported}); no migration is defined, re-generate the IR"
            ),
            Self::NewerSchema { found, supported } => write!(
                formatter,
                "stored Project IR schema {found} was written by a newer compiler (this compiler reads {supported})"
            ),
            Self::Malformed(message) => write!(formatter, "Project IR is malformed: {message}"),
            Self::Validation(diagnostics) => {
                writeln!(formatter, "Project IR failed structural validation:")?;
                for diagnostic in diagnostics {
                    write!(formatter, "  [{}] {}", diagnostic.code, diagnostic.message)?;
                    if let Some(path) = &diagnostic.path {
                        write!(formatter, " ({path})")?;
                    }
                    writeln!(formatter)?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ProjectIrError {}

impl<'de> Deserialize<'de> for ProjectIr {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        Self::from_stored_json_value(&value).map_err(serde::de::Error::custom)
    }
}

impl ProjectIr {
    /// Structural validation of an already decoded document.
    pub fn validate(&self) -> ProjectIrValidation {
        let mut validator = ProjectIrValidator::new(self);
        validator.validate();
        ProjectIrValidation {
            diagnostics: validator.diagnostics,
        }
    }

    /// Canonical JSON representation (fixed field order, sorted map keys).
    pub fn to_json_string(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Strict stored-document reader with duplicate-key rejection and the
    /// schema migration/rejection policy.
    pub fn from_stored_json_str(text: &str) -> Result<Self, ProjectIrError> {
        reject_duplicate_object_keys(text).map_err(ProjectIrError::Malformed)?;
        let value: serde_json::Value = serde_json::from_str(text)
            .map_err(|error| ProjectIrError::Malformed(format!("invalid JSON: {error}")))?;
        Self::from_stored_json_value(&value)
    }

    /// Strict stored-document reader from a decoded JSON value.
    pub fn from_stored_json_value(value: &serde_json::Value) -> Result<Self, ProjectIrError> {
        let schema_version = value
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| {
                ProjectIrError::Malformed("$.schema_version must be a non-negative integer".into())
            })?;
        let schema_version = u32::try_from(schema_version)
            .map_err(|_| ProjectIrError::Malformed("$.schema_version is out of range".into()))?;
        match schema_version.cmp(&PROJECT_IR_SCHEMA_VERSION) {
            std::cmp::Ordering::Less => Err(ProjectIrError::OutdatedSchema {
                found: schema_version,
                supported: PROJECT_IR_SCHEMA_VERSION,
            }),
            std::cmp::Ordering::Greater => Err(ProjectIrError::NewerSchema {
                found: schema_version,
                supported: PROJECT_IR_SCHEMA_VERSION,
            }),
            std::cmp::Ordering::Equal => {
                let wire: ProjectIrWire = serde_json::from_value(value.clone())
                    .map_err(|error| ProjectIrError::Malformed(error.to_string()))?;
                let ir = ProjectIr::from(wire);
                let validation = ir.validate();
                if validation.is_valid() {
                    Ok(ir)
                } else {
                    Err(ProjectIrError::Validation(validation.diagnostics))
                }
            }
        }
    }
}

struct ProjectIrValidator<'a> {
    ir: &'a ProjectIr,
    diagnostics: Vec<ProjectIrDiagnostic>,
}

impl<'a> ProjectIrValidator<'a> {
    fn new(ir: &'a ProjectIr) -> Self {
        Self {
            ir,
            diagnostics: Vec::new(),
        }
    }

    fn fail(&mut self, code: &str, message: impl Into<String>, path: Option<String>) {
        self.diagnostics.push(ProjectIrDiagnostic {
            code: code.to_string(),
            message: message.into(),
            path,
        });
    }

    fn validate(&mut self) {
        self.validate_schema_and_metadata();
        let component_ids = self.validate_components();
        let source_files = self.validate_source_map(&component_ids);
        let unit_ids = self.validate_units(&component_ids, &source_files);
        let module_ids = self.validate_modules(&unit_ids, &component_ids, &source_files);
        self.validate_symbols(&unit_ids, &module_ids, &component_ids, &source_files);
        self.validate_dependency_graph(&component_ids, &module_ids);
        self.validate_contracts_and_inventory(&component_ids, &source_files);
        self.validate_feature_evidence(&unit_ids, &source_files);
        self.validate_diagnostics();
    }

    fn validate_schema_and_metadata(&mut self) {
        if self.ir.schema_version != PROJECT_IR_SCHEMA_VERSION {
            self.fail(
                "invalid_schema_version",
                format!(
                    "Project IR schema {} is not supported (expected {})",
                    self.ir.schema_version, PROJECT_IR_SCHEMA_VERSION
                ),
                None,
            );
        }
        if self.ir.metadata.schema_version != self.ir.schema_version {
            self.fail(
                "schema_version_mismatch",
                "$.metadata.schema_version differs from $.schema_version",
                None,
            );
        }
        if self.ir.metadata.ir_version != PROJECT_IR_VERSION {
            self.fail(
                "invalid_ir_version",
                format!(
                    "Project IR version `{}` is not supported (expected `{PROJECT_IR_VERSION}`)",
                    self.ir.metadata.ir_version
                ),
                None,
            );
        }
        if !is_canonical_root(&self.ir.metadata.project_root) {
            self.fail(
                "unsafe_project_root",
                "$.metadata.project_root must be an absolute path with forward slashes",
                Some(self.ir.metadata.project_root.clone()),
            );
        }
    }

    fn validate_components(&mut self) -> BTreeSet<String> {
        let mut ids = BTreeSet::new();
        for (index, component) in self.ir.components.iter().enumerate() {
            if !ids.insert(component.id.clone()) {
                self.fail(
                    "duplicate_component_id",
                    format!("duplicate component ID `{}`", component.id),
                    None,
                );
            }
            if component.root.is_empty() && !is_canonical_root(&self.ir.metadata.project_root) {
                self.fail("unsafe_root_path", "repository root is invalid", None);
            } else if !component.root.is_empty() && !is_safe_relative_path(&component.root) {
                self.fail(
                    "unsafe_component_root",
                    format!(
                        "component root `{}` is not a safe relative path",
                        component.root
                    ),
                    Some(component.root.clone()),
                );
            }
            if index > 0 && self.ir.components[index - 1].id >= component.id {
                self.fail(
                    "unordered_components",
                    "components must be sorted by ID",
                    None,
                );
            }
        }
        for component in &self.ir.components {
            if let Some(parent) = &component.parent_id {
                if !ids.contains(parent) {
                    self.fail(
                        "unknown_component_parent",
                        format!(
                            "component `{}` references unknown parent `{parent}`",
                            component.id
                        ),
                        None,
                    );
                }
            }
            for group in &component.language_groups {
                if group.is_empty() {
                    self.fail(
                        "empty_language_group_reference",
                        format!(
                            "component `{}` has an empty language group ID",
                            component.id
                        ),
                        None,
                    );
                }
            }
            if !is_sorted_unique(&component.language_groups) {
                self.fail(
                    "unordered_language_groups",
                    format!(
                        "component `{}` language group references must be sorted and unique",
                        component.id
                    ),
                    None,
                );
            }
        }
        ids
    }

    /// Returns `source_file_id -> (relative_path, size_bytes)`.
    fn validate_source_map(
        &mut self,
        component_ids: &BTreeSet<String>,
    ) -> BTreeMap<String, (String, u64)> {
        let mut by_id = BTreeMap::new();
        let mut paths = BTreeSet::new();
        let mut case_folded = BTreeMap::<String, String>::new();
        for (index, entry) in self.ir.source_map.entries.iter().enumerate() {
            if by_id
                .insert(
                    entry.source_file_id.clone(),
                    (entry.relative_path.clone(), entry.size_bytes),
                )
                .is_some()
            {
                self.fail(
                    "duplicate_source_file_id",
                    format!("duplicate source file ID `{}`", entry.source_file_id),
                    Some(entry.relative_path.clone()),
                );
            }
            if !paths.insert(entry.relative_path.clone()) {
                self.fail(
                    "duplicate_source_path",
                    format!("duplicate source path `{}`", entry.relative_path),
                    Some(entry.relative_path.clone()),
                );
            }
            let folded = entry.relative_path.to_ascii_lowercase();
            if let Some(previous) = case_folded.insert(folded, entry.relative_path.clone()) {
                self.fail(
                    "case_insensitive_path_collision",
                    format!(
                        "`{}` and `{}` collide under case-insensitive path comparison",
                        previous, entry.relative_path
                    ),
                    Some(entry.relative_path.clone()),
                );
            }
            if !is_safe_relative_path(&entry.relative_path) {
                self.fail(
                    "unsafe_source_path",
                    format!(
                        "source path `{}` is not a safe relative path",
                        entry.relative_path
                    ),
                    Some(entry.relative_path.clone()),
                );
            }
            if let Some(component) = &entry.component_id {
                if !component_ids.contains(component) {
                    self.fail(
                        "unknown_component_reference",
                        format!(
                            "source `{}` references unknown component `{component}`",
                            entry.source_file_id
                        ),
                        Some(entry.relative_path.clone()),
                    );
                }
            }
            if index > 0
                && self.ir.source_map.entries[index - 1].source_file_id >= entry.source_file_id
            {
                self.fail(
                    "unordered_source_map",
                    "source_map entries must be sorted by source_file_id",
                    None,
                );
            }
        }
        by_id
    }

    fn validate_units(
        &mut self,
        component_ids: &BTreeSet<String>,
        source_files: &BTreeMap<String, (String, u64)>,
    ) -> BTreeMap<String, String> {
        let mut unit_ids = BTreeMap::new();
        for (index, unit) in self.ir.language_units.iter().enumerate() {
            if unit_ids
                .insert(unit.id.clone(), unit.language_id.clone())
                .is_some()
            {
                self.fail(
                    "duplicate_unit_id",
                    format!("duplicate IR unit ID `{}`", unit.id),
                    None,
                );
            }
            if index > 0 && self.ir.language_units[index - 1].id >= unit.id {
                self.fail(
                    "unordered_language_units",
                    "language_units must be sorted by ID",
                    None,
                );
            }
            if semantic_profile_for(&unit.language_id) != Some(unit.semantic_profile.as_str()) {
                self.fail(
                    "invalid_language_profile",
                    format!(
                        "unit `{}` claims language `{}` with profile `{}`",
                        unit.id, unit.language_id, unit.semantic_profile
                    ),
                    None,
                );
            }
            if !component_ids.contains(&unit.component_id) {
                self.fail(
                    "unknown_unit_component",
                    format!(
                        "unit `{}` references unknown component `{}`",
                        unit.id, unit.component_id
                    ),
                    None,
                );
            }
            if unit.frontend_id.is_empty() || unit.frontend_version.is_empty() {
                self.fail(
                    "missing_frontend_identity",
                    format!("unit `{}` must record frontend ID and version", unit.id),
                    None,
                );
            }
            if unit.group_id.is_empty() {
                self.fail(
                    "missing_group_identity",
                    format!("unit `{}` must record a language group ID", unit.id),
                    None,
                );
            }
            if unit.source_files.is_empty() || !is_sorted_unique(&unit.source_files) {
                self.fail(
                    "invalid_unit_source_files",
                    format!(
                        "unit `{}` source_files must be a non-empty sorted unique list",
                        unit.id
                    ),
                    None,
                );
            }
            let mut allowed_paths = BTreeSet::new();
            for file_id in &unit.source_files {
                let Some((path, size)) = source_files.get(file_id) else {
                    self.fail(
                        "unknown_unit_source_file",
                        format!(
                            "unit `{}` references unknown source file `{file_id}`",
                            unit.id
                        ),
                        None,
                    );
                    continue;
                };
                allowed_paths.insert((file_id.clone(), path.clone(), *size));
                let entry = self
                    .ir
                    .source_map
                    .entries
                    .iter()
                    .find(|entry| &entry.source_file_id == file_id);
                if let Some(entry) = entry {
                    if entry.group_id.as_deref() != Some(unit.group_id.as_str())
                        || entry.component_id.as_deref() != Some(unit.component_id.as_str())
                        || entry.language_id.as_deref() != Some(unit.language_id.as_str())
                    {
                        self.fail(
                            "unit_boundary_violation",
                            format!(
                                "source `{file_id}` does not belong to unit `{}` component/group/language",
                                unit.id
                            ),
                            Some(path.clone()),
                        );
                    }
                }
            }
            if unit.ir.metadata.schema_version != SEMANTIC_IR_SCHEMA_VERSION {
                self.fail(
                    "invalid_unit_ir_schema",
                    format!(
                        "unit `{}` embeds SemanticIr schema {} (expected {})",
                        unit.id, unit.ir.metadata.schema_version, SEMANTIC_IR_SCHEMA_VERSION
                    ),
                    None,
                );
            }
            if unit.ir.metadata.source_language != unit.language_id {
                self.fail(
                    "unit_language_mismatch",
                    format!(
                        "unit `{}` declares `{}` but its SemanticIr declares `{}`",
                        unit.id, unit.language_id, unit.ir.metadata.source_language
                    ),
                    None,
                );
            }
            let inner_validation = unit.ir.validate();
            for diagnostic in inner_validation.diagnostics {
                self.fail(
                    "invalid_unit_ir",
                    format!("unit `{}`: {}", unit.id, diagnostic.message),
                    diagnostic.span.map(|span| span.source_id),
                );
            }
            self.validate_unit_spans(
                &unit.id,
                &unit.ir,
                &allowed_paths,
                unit.semantic_profile == "javascript-jsdoc-v1",
            );
        }
        unit_ids
    }

    fn validate_unit_spans(
        &mut self,
        unit_id: &str,
        ir: &SemanticIr,
        allowed: &BTreeSet<(String, String, u64)>,
        // JSDoc JavaScript spans address the normalized TypeScript text
        // produced from the original `.js` source (the JSDoc types are
        // rewritten as annotations), so original byte lengths do not bound
        // them. Path containment above still applies to every unit.
        normalized_spans: bool,
    ) {
        let by_path = allowed
            .iter()
            .map(|(_, path, size)| (path.clone(), *size))
            .collect::<BTreeMap<_, _>>();
        let mut reported = BTreeSet::new();
        ir.walk_spans(&mut |_, span| {
            let key = (
                span.source_id.clone(),
                span.start_byte,
                span.end_byte,
            );
            if !reported.insert(key) {
                return;
            }
            match by_path.get(&span.source_id) {
                None => self.fail(
                    "span_outside_unit_sources",
                    format!(
                        "unit `{unit_id}` emitted a span referencing `{}`, which was not given to its frontend",
                        span.source_id
                    ),
                    Some(span.source_id.clone()),
                ),
                Some(size)
                    if !normalized_spans
                        && (span.start_byte > span.end_byte || span.end_byte > *size) =>
                {
                    self.fail(
                        "span_out_of_bounds",
                        format!(
                            "unit `{unit_id}` emitted span {}..{} outside `{}` ({} bytes)",
                            span.start_byte, span.end_byte, span.source_id, size
                        ),
                        Some(span.source_id.clone()),
                    )
                }
                _ => {}
            }
        });
    }

    fn validate_modules(
        &mut self,
        unit_ids: &BTreeMap<String, String>,
        component_ids: &BTreeSet<String>,
        source_files: &BTreeMap<String, (String, u64)>,
    ) -> BTreeSet<String> {
        let mut module_ids = BTreeSet::new();
        for (index, module) in self.ir.project_modules.iter().enumerate() {
            if !module_ids.insert(module.id.clone()) {
                self.fail(
                    "duplicate_module_id",
                    format!("duplicate project module ID `{}`", module.id),
                    None,
                );
            }
            if index > 0 && self.ir.project_modules[index - 1].id >= module.id {
                self.fail(
                    "unordered_project_modules",
                    "project_modules must be sorted by ID",
                    None,
                );
            }
            if !component_ids.contains(&module.component_id) {
                self.fail(
                    "unknown_module_component",
                    format!(
                        "module `{}` references unknown component `{}`",
                        module.id, module.component_id
                    ),
                    None,
                );
            }
            let Some(language) = unit_ids.get(&module.unit_id) else {
                self.fail(
                    "unknown_module_unit",
                    format!(
                        "module `{}` references unknown unit `{}`",
                        module.id, module.unit_id
                    ),
                    None,
                );
                continue;
            };
            if module.language_id != *language {
                self.fail(
                    "module_language_mismatch",
                    format!(
                        "module `{}` declares language `{}` but its unit is `{}`",
                        module.id, module.language_id, language
                    ),
                    None,
                );
            }
            if let Some(file_id) = &module.source_file_id {
                if !source_files.contains_key(file_id) {
                    self.fail(
                        "unknown_module_source_file",
                        format!(
                            "module `{}` references unknown source `{file_id}`",
                            module.id
                        ),
                        None,
                    );
                }
            }
            if let Some(span) = &module.span {
                if source_files
                    .get(&format!("file:{}", span.source_id))
                    .is_none_or(|(_, size)| {
                        span.start_byte > span.end_byte || span.end_byte > *size
                    })
                {
                    self.fail(
                        "invalid_module_span",
                        format!("module `{}` has a span outside its source files", module.id),
                        Some(span.source_id.clone()),
                    );
                }
            }
        }
        module_ids
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_symbols(
        &mut self,
        unit_ids: &BTreeMap<String, String>,
        module_ids: &BTreeSet<String>,
        component_ids: &BTreeSet<String>,
        source_files: &BTreeMap<String, (String, u64)>,
    ) {
        // JSDoc JavaScript symbol spans address normalized text; see
        // `validate_unit_spans`.
        let unit_profiles: BTreeMap<&str, &str> = self
            .ir
            .language_units
            .iter()
            .map(|unit| (unit.id.as_str(), unit.semantic_profile.as_str()))
            .collect();
        let mut symbol_ids = BTreeMap::<String, &ProjectSymbol>::new();
        for (index, symbol) in self.ir.symbol_index.symbols.iter().enumerate() {
            if symbol_ids.insert(symbol.id.clone(), symbol).is_some() {
                self.fail(
                    "duplicate_symbol_id",
                    format!("duplicate symbol ID `{}`", symbol.id),
                    None,
                );
            }
            if index > 0 && self.ir.symbol_index.symbols[index - 1].id >= symbol.id {
                self.fail(
                    "unordered_symbols",
                    "symbol_index.symbols must be sorted by ID",
                    None,
                );
            }
            if symbol.name.is_empty() || symbol.qualified_name.is_empty() {
                self.fail(
                    "empty_symbol_name",
                    format!("symbol `{}` has an empty name or qualified name", symbol.id),
                    None,
                );
            }
            if !SYMBOL_RESOLUTIONS.contains(&symbol.resolution.as_str()) {
                self.fail(
                    "invalid_symbol_resolution",
                    format!(
                        "symbol `{}` has unknown resolution `{}`",
                        symbol.id, symbol.resolution
                    ),
                    None,
                );
            }
            if !SYMBOL_VISIBILITIES.contains(&symbol.visibility.as_str()) {
                self.fail(
                    "invalid_symbol_visibility",
                    format!(
                        "symbol `{}` has unknown visibility `{}`",
                        symbol.id, symbol.visibility
                    ),
                    None,
                );
            }
            if !component_ids.contains(&symbol.component_id) {
                self.fail(
                    "unknown_symbol_component",
                    format!(
                        "symbol `{}` references unknown component `{}`",
                        symbol.id, symbol.component_id
                    ),
                    None,
                );
            }
            if !module_ids.contains(&symbol.module_id) {
                self.fail(
                    "unknown_symbol_module",
                    format!(
                        "symbol `{}` references unknown module `{}`",
                        symbol.id, symbol.module_id
                    ),
                    None,
                );
            }
            if unit_ids.get(&symbol.unit_id) != Some(&symbol.language_id) {
                self.fail(
                    "symbol_unit_mismatch",
                    format!(
                        "symbol `{}` declares language `{}` inconsistent with unit `{}`",
                        symbol.id, symbol.language_id, symbol.unit_id
                    ),
                    None,
                );
            }
            let source_id = format!("file:{}", symbol.span.source_id);
            match source_files.get(&source_id) {
                None => self.fail(
                    "symbol_span_outside_sources",
                    format!(
                        "symbol `{}` span references unknown source `{}`",
                        symbol.id, symbol.span.source_id
                    ),
                    Some(symbol.span.source_id.clone()),
                ),
                Some((_, size))
                    if unit_profiles.get(symbol.unit_id.as_str())
                        != Some(&"javascript-jsdoc-v1")
                        && (symbol.span.start_byte > symbol.span.end_byte
                            || symbol.span.end_byte > *size) =>
                {
                    self.fail(
                        "symbol_span_out_of_bounds",
                        format!("symbol `{}` span is out of bounds", symbol.id),
                        Some(symbol.span.source_id.clone()),
                    )
                }
                _ => {}
            }
            if !symbol.qualified_name.contains(&symbol.component_id) {
                self.fail(
                    "symbol_qualified_name_not_component_scoped",
                    format!(
                        "symbol `{}` qualified name `{}` does not scope its component `{}`",
                        symbol.id, symbol.qualified_name, symbol.component_id
                    ),
                    None,
                );
            }
        }
        let mut expected = BTreeMap::<String, Vec<String>>::new();
        for (id, symbol) in &symbol_ids {
            expected
                .entry(symbol.qualified_name.clone())
                .or_default()
                .push(id.clone());
        }
        for values in expected.values_mut() {
            values.sort();
        }
        if self.ir.symbol_index.by_qualified_name != expected {
            self.fail(
                "invalid_symbol_index",
                "symbol_index.by_qualified_name does not match the component-scoped symbols",
                None,
            );
        }
    }

    fn validate_dependency_graph(
        &mut self,
        component_ids: &BTreeSet<String>,
        module_ids: &BTreeSet<String>,
    ) {
        let graph = &self.ir.dependency_graph;
        if !is_sorted_unique(&graph.nodes) {
            self.fail(
                "unordered_graph_nodes",
                "dependency_graph.nodes must be sorted and unique",
                None,
            );
        }
        let allowed_nodes = component_ids
            .union(module_ids)
            .cloned()
            .collect::<BTreeSet<_>>();
        for node in &graph.nodes {
            if !allowed_nodes.contains(node) {
                self.fail(
                    "unknown_graph_node",
                    format!("dependency graph node `{node}` is neither a component nor a module"),
                    None,
                );
            }
        }
        let nodes = graph.nodes.iter().cloned().collect::<BTreeSet<_>>();
        let mut edge_ids = BTreeSet::new();
        for (index, edge) in graph.edges.iter().enumerate() {
            if !edge_ids.insert(edge.id.clone()) {
                self.fail(
                    "duplicate_edge_id",
                    format!("duplicate dependency edge ID `{}`", edge.id),
                    None,
                );
            }
            if index > 0 && graph.edges[index - 1].id >= edge.id {
                self.fail(
                    "unordered_graph_edges",
                    "dependency_graph.edges must be sorted by ID",
                    None,
                );
            }
            if !nodes.contains(&edge.from) || !nodes.contains(&edge.to) {
                self.fail(
                    "invalid_edge_endpoint",
                    format!(
                        "edge `{}` references non-node endpoints `{}` -> `{}`",
                        edge.id, edge.from, edge.to
                    ),
                    None,
                );
            }
            if !EDGE_PROVENANCE.contains(&edge.provenance.as_str()) {
                self.fail(
                    "invalid_edge_provenance",
                    format!(
                        "edge `{}` has unknown provenance `{}`",
                        edge.id, edge.provenance
                    ),
                    None,
                );
            }
            if !EDGE_STATUSES.contains(&edge.status.as_str()) {
                self.fail(
                    "invalid_edge_status",
                    format!("edge `{}` has unknown status `{}`", edge.id, edge.status),
                    None,
                );
            }
        }
        let mut previous_cycle: Option<&Vec<String>> = None;
        for cycle in &graph.cycles {
            if cycle.len() < 2
                && !cycle.first().is_some_and(|node| {
                    graph
                        .edges
                        .iter()
                        .any(|edge| edge.from == *node && edge.to == *node)
                })
            {
                self.fail(
                    "invalid_cycle",
                    "dependency graph cycles must contain at least two nodes or a self-loop",
                    None,
                );
            }
            if cycle.iter().any(|node| !nodes.contains(node)) || !is_sorted_unique(cycle) {
                self.fail(
                    "invalid_cycle_nodes",
                    "cycle contains unknown or unsorted/duplicate nodes",
                    None,
                );
            }
            if let Some(previous) = previous_cycle {
                if previous >= cycle {
                    self.fail(
                        "unordered_cycles",
                        "dependency_graph.cycles must be sorted and unique",
                        None,
                    );
                }
            }
            previous_cycle = Some(cycle);
        }
    }

    fn validate_contracts_and_inventory(
        &mut self,
        component_ids: &BTreeSet<String>,
        source_files: &BTreeMap<String, (String, u64)>,
    ) {
        let paths = source_files
            .values()
            .map(|(path, _)| path.as_str())
            .collect::<BTreeSet<_>>();
        fn check_collection<T: HasIdAndPath>(
            validator: &mut ProjectIrValidator<'_>,
            what: &str,
            items: &[T],
            paths: &BTreeSet<&str>,
            component_ids: &BTreeSet<String>,
        ) {
            let mut ids = BTreeSet::new();
            for (index, item) in items.iter().enumerate() {
                if !ids.insert(item.id()) {
                    validator.fail(
                        "duplicate_inventory_id",
                        format!("duplicate {what} ID `{}`", item.id()),
                        Some(item.path().to_string()),
                    );
                }
                if index > 0 && items[index - 1].id() >= item.id() {
                    validator.fail(
                        "unordered_inventory_collection",
                        format!("{what} must be sorted by ID"),
                        None,
                    );
                }
                if !is_safe_relative_path(item.path()) || !paths.contains(item.path()) {
                    validator.fail(
                        "unknown_or_unsafe_inventory_path",
                        format!(
                            "{what} `{}` references unknown or unsafe path `{}`",
                            item.id(),
                            item.path()
                        ),
                        Some(item.path().to_string()),
                    );
                }
                if let Some(component) = item.component_id() {
                    if !component_ids.contains(component) {
                        validator.fail(
                            "unknown_inventory_component",
                            format!(
                                "{what} `{}` references unknown component `{component}`",
                                item.id()
                            ),
                            Some(item.path().to_string()),
                        );
                    }
                }
            }
        }
        check_collection(self, "contract", &self.ir.contracts, &paths, component_ids);
        check_collection(self, "resource", &self.ir.resources, &paths, component_ids);
        check_collection(
            self,
            "configuration",
            &self.ir.configuration_inventory,
            &paths,
            component_ids,
        );
        for contract in &self.ir.contracts {
            if contract.confidence > 100 {
                self.fail(
                    "invalid_confidence",
                    format!("contract `{}` confidence exceeds 100", contract.id),
                    Some(contract.path.clone()),
                );
            }
        }
    }

    fn validate_feature_evidence(
        &mut self,
        unit_ids: &BTreeMap<String, String>,
        source_files: &BTreeMap<String, (String, u64)>,
    ) {
        let mut ids = BTreeSet::new();
        for (index, evidence) in self.ir.feature_evidence.iter().enumerate() {
            if !ids.insert(evidence.id.clone()) {
                self.fail(
                    "duplicate_feature_evidence_id",
                    format!("duplicate feature evidence ID `{}`", evidence.id),
                    None,
                );
            }
            if index > 0 && self.ir.feature_evidence[index - 1].id >= evidence.id {
                self.fail(
                    "unordered_feature_evidence",
                    "feature_evidence must be sorted by ID",
                    None,
                );
            }
            if !FEATURE_STATUSES.contains(&evidence.status.as_str()) {
                self.fail(
                    "invalid_feature_status",
                    format!(
                        "feature evidence `{}` has unknown status `{}`",
                        evidence.id, evidence.status
                    ),
                    None,
                );
            }
            if let Some(unit_id) = &evidence.unit_id {
                if !unit_ids.contains_key(unit_id) {
                    self.fail(
                        "unknown_evidence_unit",
                        format!(
                            "feature evidence `{}` references unknown unit `{unit_id}`",
                            evidence.id
                        ),
                        None,
                    );
                }
            }
            if let Some(file_id) = &evidence.source_file_id {
                if !source_files.contains_key(file_id) {
                    self.fail(
                        "unknown_evidence_source",
                        format!(
                            "feature evidence `{}` references unknown source `{file_id}`",
                            evidence.id
                        ),
                        None,
                    );
                }
            }
        }
    }

    fn validate_diagnostics(&mut self) {
        for diagnostic in &self.ir.diagnostics {
            if diagnostic.code.is_empty()
                || diagnostic.stage.is_empty()
                || diagnostic.message.is_empty()
            {
                self.fail(
                    "invalid_diagnostic",
                    "project diagnostics must have code, stage and message",
                    None,
                );
            }
        }
    }
}

trait HasIdAndPath {
    fn id(&self) -> &str;
    fn path(&self) -> &str;
    fn component_id(&self) -> Option<&str>;
}

impl HasIdAndPath for ExternalContract {
    fn id(&self) -> &str {
        &self.id
    }
    fn path(&self) -> &str {
        &self.path
    }
    fn component_id(&self) -> Option<&str> {
        self.source_component_id.as_deref()
    }
}

impl HasIdAndPath for ProjectResource {
    fn id(&self) -> &str {
        &self.id
    }
    fn path(&self) -> &str {
        &self.path
    }
    fn component_id(&self) -> Option<&str> {
        self.component_id.as_deref()
    }
}

impl HasIdAndPath for ConfigReference {
    fn id(&self) -> &str {
        &self.id
    }
    fn path(&self) -> &str {
        &self.path
    }
    fn component_id(&self) -> Option<&str> {
        self.component_id.as_deref()
    }
}

fn is_sorted_unique(values: &[String]) -> bool {
    values.windows(2).all(|pair| pair[0] < pair[1])
}

/// Rejects duplicate object keys during JSON parsing, which `serde_json::Value`
/// otherwise silently collapses.
fn reject_duplicate_object_keys(text: &str) -> Result<(), String> {
    use serde::de::DeserializeSeed;
    struct KeyChecker;
    impl<'de> serde::de::Visitor<'de> for KeyChecker {
        type Value = ();
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a JSON value")
        }
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<(), E> {
            Ok(())
        }
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<(), E> {
            Ok(())
        }
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<(), E> {
            Ok(())
        }
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<(), E> {
            Ok(())
        }
        fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<(), E> {
            Ok(())
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<(), E> {
            Ok(())
        }
        fn visit_map<A>(self, mut map: A) -> Result<(), A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            let mut keys = HashSet::new();
            while let Some(key) = map.next_key::<String>()? {
                if !keys.insert(key.clone()) {
                    return Err(serde::de::Error::custom(format!(
                        "duplicate JSON object key `{key}`"
                    )));
                }
                map.next_value_seed(ValueChecker)?;
            }
            Ok(())
        }
        fn visit_seq<A>(self, mut seq: A) -> Result<(), A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            while seq.next_element_seed(ValueChecker)?.is_some() {}
            Ok(())
        }
    }
    struct ValueChecker;
    impl<'de> serde::de::DeserializeSeed<'de> for ValueChecker {
        type Value = ();
        fn deserialize<D>(self, deserializer: D) -> Result<(), D::Error>
        where
            D: serde::de::Deserializer<'de>,
        {
            deserializer.deserialize_any(KeyChecker)
        }
    }
    let mut deserializer = serde_json::Deserializer::from_str(text);
    ValueChecker
        .deserialize(&mut deserializer)
        .map_err(|error| error.to_string())
}
