use serde::{ser::SerializeStruct, Serialize, Serializer};
use std::collections::BTreeMap;
use std::sync::Arc;

pub mod project_ir;
pub mod semantic_ir;
pub use project_ir::*;
pub use semantic_ir::*;
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envelope<T> {
    pub ok: bool,
    pub status: String,
    pub request_id: Option<String>,
    pub data: T,
    pub diagnostics: Vec<Diagnostic>,
    pub next_actions: Vec<String>,
}

impl<T> Envelope<T> {
    pub fn success(status: impl Into<String>, data: T) -> Self {
        Self {
            ok: true,
            status: status.into(),
            request_id: None,
            data,
            diagnostics: Vec::new(),
            next_actions: Vec::new(),
        }
    }
}

impl<T: Serialize> Serialize for Envelope<T> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("Envelope", 6)?;
        state.serialize_field("ok", &self.ok)?;
        state.serialize_field("status", &self.status)?;
        state.serialize_field("request_id", &self.request_id)?;
        state.serialize_field("data", &self.data)?;
        state.serialize_field("diagnostics", &self.diagnostics)?;
        state.serialize_field("next_actions", &self.next_actions)?;
        state.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Diagnostic {
    pub code: String,
    pub severity: Severity,
    pub stage: String,
    pub message: String,
    pub remediation: Option<String>,
}

impl Serialize for Diagnostic {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("Diagnostic", 5)?;
        state.serialize_field("code", &self.code)?;
        state.serialize_field("severity", &self.severity)?;
        state.serialize_field("stage", &self.stage)?;
        state.serialize_field("message", &self.message)?;
        state.serialize_field("remediation", &self.remediation)?;
        state.end()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

impl Serialize for Severity {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        })
    }
}

impl<'de> serde::Deserialize<'de> for Severity {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match String::deserialize(deserializer)?.as_str() {
            "info" => Ok(Self::Info),
            "warning" => Ok(Self::Warning),
            "error" => Ok(Self::Error),
            other => Err(serde::de::Error::custom(format!(
                "unknown diagnostic severity `{other}`"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub kind: String,
    pub value: String,
    pub path: String,
    pub confidence: u8,
}

impl Serialize for Evidence {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("Evidence", 4)?;
        state.serialize_field("kind", &self.kind)?;
        state.serialize_field("value", &self.value)?;
        state.serialize_field("path", &self.path)?;
        state.serialize_field("confidence", &self.confidence)?;
        state.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Technology {
    pub name: String,
    pub category: String,
    pub evidence: Vec<Evidence>,
}

impl Serialize for Technology {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("Technology", 3)?;
        state.serialize_field("name", &self.name)?;
        state.serialize_field("category", &self.category)?;
        state.serialize_field("evidence", &self.evidence)?;
        state.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectAnalysis {
    pub schema_version: u32,
    pub root: String,
    pub languages: Vec<Technology>,
    pub frameworks: Vec<Technology>,
    pub build_tools: Vec<Technology>,
    pub dependencies: Vec<String>,
    pub ignored_directories: Vec<String>,
    pub files_scanned: usize,
    pub candidate_projects: Vec<String>,
    pub workspace_manifests: Vec<String>,
    pub workspace_members: Vec<String>,
    pub local_dependency_edges: Vec<ProjectDependencyEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDependencyEdge {
    pub source_manifest: String,
    pub target_manifest: String,
    pub dependency: String,
}

impl Serialize for ProjectDependencyEdge {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("ProjectDependencyEdge", 3)?;
        state.serialize_field("source_manifest", &self.source_manifest)?;
        state.serialize_field("target_manifest", &self.target_manifest)?;
        state.serialize_field("dependency", &self.dependency)?;
        state.end()
    }
}

impl Serialize for ProjectAnalysis {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("ProjectAnalysis", 12)?;
        state.serialize_field("schema_version", &self.schema_version)?;
        state.serialize_field("root", &self.root)?;
        state.serialize_field("languages", &self.languages)?;
        state.serialize_field("frameworks", &self.frameworks)?;
        state.serialize_field("build_tools", &self.build_tools)?;
        state.serialize_field("dependencies", &self.dependencies)?;
        state.serialize_field("ignored_directories", &self.ignored_directories)?;
        state.serialize_field("files_scanned", &self.files_scanned)?;
        state.serialize_field("candidate_projects", &self.candidate_projects)?;
        state.serialize_field("workspace_manifests", &self.workspace_manifests)?;
        state.serialize_field("workspace_members", &self.workspace_members)?;
        state.serialize_field("local_dependency_edges", &self.local_dependency_edges)?;
        state.end()
    }
}

/// One explicit dependency mapping produced by the built-in table or a
/// dependency-resolver plugin. The host validates plugin rows before they are
/// accepted; a plugin never decides on its own that a mapping is valid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyMapping {
    pub source_ecosystem: String,
    pub source: String,
    pub source_version: Option<String>,
    pub target_ecosystem: String,
    pub target: Option<String>,
    pub target_version: Option<String>,
    /// One of direct, adapter, manual, or unsupported.
    pub resolution: String,
    /// One of exact, compatible, partial, unavailable, or unsupported.
    pub status: String,
    pub note: String,
    /// `builtin` or an installed plugin identity such as `resolver@1.2.0`.
    pub provenance: String,
}

impl Serialize for DependencyMapping {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("DependencyMapping", 10)?;
        state.serialize_field("source_ecosystem", &self.source_ecosystem)?;
        state.serialize_field("source", &self.source)?;
        state.serialize_field("source_version", &self.source_version)?;
        state.serialize_field("target_ecosystem", &self.target_ecosystem)?;
        state.serialize_field("target", &self.target)?;
        state.serialize_field("target_version", &self.target_version)?;
        state.serialize_field("resolution", &self.resolution)?;
        state.serialize_field("status", &self.status)?;
        state.serialize_field("note", &self.note)?;
        state.serialize_field("provenance", &self.provenance)?;
        state.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetSpec {
    pub language: String,
    pub framework: Option<String>,
    pub platform: Option<String>,
}

impl Serialize for TargetSpec {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("TargetSpec", 3)?;
        state.serialize_field("language", &self.language)?;
        state.serialize_field("framework", &self.framework)?;
        state.serialize_field("platform", &self.platform)?;
        state.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchitectureSpec {
    pub schema_version: u32,
    pub project_name: String,
    pub mode: String,
    pub targets: BTreeMap<String, TargetSpec>,
    pub output_strategy: String,
}

impl Serialize for ArchitectureSpec {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("ArchitectureSpec", 5)?;
        state.serialize_field("schema_version", &self.schema_version)?;
        state.serialize_field("project_name", &self.project_name)?;
        state.serialize_field("mode", &self.mode)?;
        state.serialize_field("targets", &self.targets)?;
        state.serialize_field("output_strategy", &self.output_strategy)?;
        state.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrNode {
    pub kind: String,
    pub name: String,
    pub language: Option<String>,
    pub framework: Option<String>,
    pub platform: Option<String>,
    pub status: String,
}

impl Serialize for IrNode {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("IrNode", 6)?;
        state.serialize_field("kind", &self.kind)?;
        state.serialize_field("name", &self.name)?;
        state.serialize_field("language", &self.language)?;
        state.serialize_field("framework", &self.framework)?;
        state.serialize_field("platform", &self.platform)?;
        state.serialize_field("status", &self.status)?;
        state.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayeredIr {
    pub schema_version: u32,
    pub source: String,
    pub nodes: Vec<IrNode>,
    pub unsupported_features: Vec<String>,
}

impl Serialize for LayeredIr {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("LayeredIr", 4)?;
        state.serialize_field("schema_version", &self.schema_version)?;
        state.serialize_field("source", &self.source)?;
        state.serialize_field("nodes", &self.nodes)?;
        state.serialize_field("unsupported_features", &self.unsupported_features)?;
        state.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanOperation {
    pub kind: String,
    pub scope: String,
    pub approval: String,
}

impl Serialize for PlanOperation {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("PlanOperation", 3)?;
        state.serialize_field("kind", &self.kind)?;
        state.serialize_field("scope", &self.scope)?;
        state.serialize_field("approval", &self.approval)?;
        state.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompilerPlan {
    pub schema_version: u32,
    pub plan_id: String,
    pub source_fingerprint: String,
    pub spec_fingerprint: String,
    pub status: String,
    pub mode: String,
    pub ir: LayeredIr,
    pub semantic_ir: Option<SemanticIr>,
    pub operations: Vec<PlanOperation>,
    pub compatibility: String,
    pub diagnostics: Vec<Diagnostic>,
    pub cache_status: String,
    pub dependency_mappings: Vec<DependencyMapping>,
}

impl Serialize for CompilerPlan {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("CompilerPlan", 13)?;
        state.serialize_field("schema_version", &self.schema_version)?;
        state.serialize_field("plan_id", &self.plan_id)?;
        state.serialize_field("source_fingerprint", &self.source_fingerprint)?;
        state.serialize_field("spec_fingerprint", &self.spec_fingerprint)?;
        state.serialize_field("status", &self.status)?;
        state.serialize_field("mode", &self.mode)?;
        state.serialize_field("ir", &self.ir)?;
        state.serialize_field("semantic_ir", &self.semantic_ir)?;
        state.serialize_field("operations", &self.operations)?;
        state.serialize_field("compatibility", &self.compatibility)?;
        state.serialize_field("diagnostics", &self.diagnostics)?;
        state.serialize_field("cache_status", &self.cache_status)?;
        state.serialize_field("dependency_mappings", &self.dependency_mappings)?;
        state.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginManifest {
    pub id: String,
    pub kind: String,
    pub source: Option<String>,
    pub target: Option<String>,
    pub status: String,
    pub license: String,
    pub conformance_status: String,
}

impl Serialize for PluginManifest {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("PluginManifest", 7)?;
        state.serialize_field("id", &self.id)?;
        state.serialize_field("kind", &self.kind)?;
        state.serialize_field("source", &self.source)?;
        state.serialize_field("target", &self.target)?;
        state.serialize_field("status", &self.status)?;
        state.serialize_field("license", &self.license)?;
        state.serialize_field("conformance_status", &self.conformance_status)?;
        state.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxParseFile {
    pub path: String,
    pub language: String,
    pub syntax_errors: usize,
    pub root_kind: String,
}

impl Serialize for SyntaxParseFile {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("SyntaxParseFile", 4)?;
        state.serialize_field("path", &self.path)?;
        state.serialize_field("language", &self.language)?;
        state.serialize_field("syntax_errors", &self.syntax_errors)?;
        state.serialize_field("root_kind", &self.root_kind)?;
        state.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxParseReport {
    pub schema_version: u32,
    pub files: Vec<SyntaxParseFile>,
    pub semantic_analysis: bool,
    pub conversion_supported: bool,
    pub unsupported_note: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeScriptDtoProperty {
    pub name: String,
    pub source_type: String,
    pub optional: bool,
    pub unsupported: Option<String>,
    pub source_span: Option<SourceSpan>,
    pub type_span: Option<SourceSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeScriptDtoImport {
    pub local_name: String,
    pub imported_name: String,
    pub module_specifier: String,
    pub resolved_source_id: Option<String>,
}

impl Serialize for TypeScriptDtoProperty {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("TypeScriptDtoProperty", 4)?;
        state.serialize_field("name", &self.name)?;
        state.serialize_field("source_type", &self.source_type)?;
        state.serialize_field("optional", &self.optional)?;
        state.serialize_field("unsupported", &self.unsupported)?;
        state.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeScriptDto {
    pub name: String,
    pub properties: Vec<TypeScriptDtoProperty>,
    pub imports: Arc<[TypeScriptDtoImport]>,
    pub unsupported: Option<String>,
    pub source_span: Option<SourceSpan>,
}

impl Serialize for TypeScriptDto {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("TypeScriptDto", 3)?;
        state.serialize_field("name", &self.name)?;
        state.serialize_field("properties", &self.properties)?;
        state.serialize_field("unsupported", &self.unsupported)?;
        state.end()
    }
}

impl Serialize for SyntaxParseReport {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("SyntaxParseReport", 5)?;
        state.serialize_field("schema_version", &self.schema_version)?;
        state.serialize_field("files", &self.files)?;
        state.serialize_field("semantic_analysis", &self.semantic_analysis)?;
        state.serialize_field("conversion_supported", &self.conversion_supported)?;
        state.serialize_field("unsupported_note", &self.unsupported_note)?;
        state.end()
    }
}
