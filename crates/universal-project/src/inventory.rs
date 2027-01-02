//! Typed, bounded, multi-language project source inventory.
//!
//! This module replaces the assumption behind [`crate::read_module_sources`]
//! that a project has exactly one source language. One bounded walk of the
//! project tree classifies every discovered path, detects languages with
//! canonical IDs, keeps nested project/component boundaries, and records
//! manifest evidence, declared dependencies and external contracts.
//!
//! The single-language reader is preserved unchanged. The selection-aware
//! adapter here reuses it so existing conversion callers keep their exact
//! behavior, while new callers can select sources by component, language,
//! path pattern or explicit file.
//!
//! Properties this module guarantees:
//!
//! - no symlink is followed and no package manager is executed;
//! - at most [`MAX_INVENTORY_ENTRIES`] directory entries are visited and at
//!   most [`MAX_INVENTORY_DIGEST_BYTES`] bytes of any file are hashed;
//! - file contents are never stored in the inventory;
//! - every collection is sorted, so two runs over the same tree produce the
//!   same inventory and the same fingerprint;
//! - secret/sensitive, ignored, vendored and generated files are classified
//!   but never treated as convertible source.

use crate::{
    canonicalize_root, collect_cargo_local_dependency_paths,
    collect_python_project_local_dependency_paths, parse_go_mod, parse_go_work, parse_gradle,
    parse_maven_pom, parse_pnpm_workspace_patterns, parse_pubspec, parse_solution,
    parse_swift_package, python_requirement, resolve_relative_manifest_path,
    resolve_workspace_members, workspace_manifest_base, workspace_path_matches, workspace_pattern,
    ProjectError, WorkspacePattern,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use universal_core::{Diagnostic, Evidence, Severity};
use walkdir::WalkDir;

pub const PROJECT_SOURCE_INVENTORY_SCHEMA_VERSION: u32 = 1;

/// Directory-entry limit for one inventory walk (same bound as the other
/// project scanners).
pub const MAX_INVENTORY_ENTRIES: usize = 500_000;
/// Largest file whose content is read into memory for manifest parsing.
pub const MAX_INVENTORY_TEXT_BYTES: u64 = 2 * 1024 * 1024;
/// Largest file whose full content is hashed for the fingerprint.
pub const MAX_INVENTORY_DIGEST_BYTES: u64 = 16 * 1024 * 1024;
/// Cap on retained diagnostics; further diagnostics are counted and reported
/// as one truncation note.
pub const MAX_INVENTORY_DIAGNOSTICS: usize = 10_000;
/// Cap on retained dependency records.
pub const MAX_INVENTORY_DEPENDENCIES: usize = 200_000;
/// Cap on recorded pruned directories.
const MAX_PRUNED_DIRECTORY_NOTES: usize = 1_000;
/// Longest accepted selection pattern, in bytes.
const MAX_SELECTION_PATTERN_BYTES: usize = 4_096;
/// Deepest accepted selection pattern, in segments.
const MAX_SELECTION_PATTERN_SEGMENTS: usize = 256;

// ---------------------------------------------------------------------------
// Language catalog
// ---------------------------------------------------------------------------

/// Canonical frontend status vocabulary (ADR 0007, section 8).
pub const STATUS_SEMANTIC: &str = "SEMANTIC";
pub const STATUS_PARTIAL: &str = "PARTIAL";
pub const STATUS_IDENTIFIED: &str = "IDENTIFIED";
pub const STATUS_UNSUPPORTED: &str = "UNSUPPORTED";

/// Languages whose semantic frontends are wired into the module reader.
pub const SUPPORTED_SOURCE_LANGUAGES: &[&str] = &[
    "typescript",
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
];

/// Every canonical language ID the detector can emit.
pub const KNOWN_LANGUAGE_IDS: &[&str] = &[
    "astro",
    "c",
    "clojure",
    "cpp",
    "csharp",
    "css",
    "dart",
    "elixir",
    "erlang",
    "fsharp",
    "go",
    "graphql",
    "haskell",
    "html",
    "java",
    "javascript",
    "julia",
    "kotlin",
    "lua",
    "nim",
    "objective-c",
    "objective-cpp",
    "ocaml",
    "perl",
    "php",
    "powershell",
    "protobuf",
    "python",
    "r",
    "ruby",
    "rust",
    "scala",
    "shell",
    "solidity",
    "sql",
    "svelte",
    "swift",
    "typescript",
    "vbnet",
    "vue",
    "zig",
];

/// Canonical language ID for `language`, or `None` when it is not a known ID.
///
/// Matching is ASCII case-insensitive; the returned ID is the canonical
/// lowercase spelling. Aliases are deliberately not accepted: `ts` is not
/// `typescript`, because an alias table is exactly how JavaScript and
/// TypeScript get conflated.
pub fn canonical_language_id(language: &str) -> Option<&'static str> {
    let lower = language.trim().to_ascii_lowercase();
    KNOWN_LANGUAGE_IDS
        .iter()
        .copied()
        .find(|known| *known == lower)
}

/// Frontend status for a canonical language ID.
///
/// This describes source-frontend availability only; it is not a claim that
/// any source/target pair converts.
pub fn frontend_status(language: &str) -> &'static str {
    match canonical_language_id(language) {
        Some(
            "typescript" | "python" | "go" | "java" | "rust" | "c" | "cpp" | "csharp" | "kotlin"
            | "dart" | "swift" | "scala" | "zig" | "php" | "vbnet" | "objective-c",
        ) => STATUS_SEMANTIC,
        Some("javascript") => STATUS_PARTIAL,
        Some(_) => STATUS_IDENTIFIED,
        None => STATUS_UNSUPPORTED,
    }
}

/// Semantic profile recorded for a language group.
fn semantic_profile(language: &str) -> &'static str {
    match language {
        "typescript" => "typescript-semantic-v1",
        "javascript" => "javascript-jsdoc-v1",
        "python" => "python-semantic-v1",
        "go" => "go-semantic-v1",
        "java" => "java-semantic-v1",
        "rust" => "rust-semantic-v1",
        "c" => "c-semantic-v1",
        "cpp" => "cpp-semantic-v1",
        "csharp" => "csharp-semantic-v1",
        "kotlin" => "kotlin-semantic-v1",
        "dart" => "dart-semantic-v1",
        "swift" => "swift-semantic-v1",
        "scala" => "scala-semantic-v1",
        "zig" => "zig-semantic-v1",
        "php" => "php-semantic-v1",
        "vbnet" => "vbnet-semantic-v1",
        "objective-c" => "objective-c-semantic-v1",
        _ => "identified-v1",
    }
}

/// Extension-to-language table. Keys are lowercase extensions without a dot.
fn language_for_extension(extension: &str) -> Option<&'static str> {
    let language = match extension {
        "ts" | "tsx" | "mts" | "cts" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" | "pyi" => "python",
        "go" => "go",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "rs" => "rust",
        "cs" => "csharp",
        "fs" | "fsx" => "fsharp",
        "vb" => "vbnet",
        "swift" => "swift",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hxx" | "hh" => "cpp",
        "m" => "objective-c",
        "mm" => "objective-cpp",
        "dart" => "dart",
        "rb" | "rake" | "gemspec" => "ruby",
        "php" => "php",
        "lua" => "lua",
        "r" => "r",
        "scala" | "sc" => "scala",
        "clj" | "cljs" | "cljc" => "clojure",
        "ex" | "exs" => "elixir",
        "erl" | "hrl" => "erlang",
        "hs" => "haskell",
        "ml" | "mli" => "ocaml",
        "jl" => "julia",
        "pl" | "pm" => "perl",
        "sh" | "bash" | "zsh" => "shell",
        "ps1" => "powershell",
        "sql" => "sql",
        "css" | "scss" | "sass" | "less" => "css",
        "html" | "htm" => "html",
        "vue" => "vue",
        "svelte" => "svelte",
        "astro" => "astro",
        "graphql" | "gql" => "graphql",
        "proto" => "protobuf",
        "sol" => "solidity",
        "zig" => "zig",
        "nim" => "nim",
        _ => return None,
    };
    Some(language)
}

/// Whether the module reader for `language` reads `relative`.
///
/// This mirrors the exact extension rules of `read_*_sources` so a language
/// group never contains a file its frontend would not read.
fn frontend_accepts(language: &str, relative: &str) -> bool {
    let name = relative.rsplit('/').next().unwrap_or(relative);
    let extension = Path::new(name)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    match language {
        "typescript" => matches!(extension, "ts" | "tsx"),
        "javascript" => matches!(extension, "js" | "jsx" | "mjs" | "cjs"),
        "python" => extension == "py",
        "go" => extension == "go" && !name.ends_with("_test.go"),
        "java" => extension == "java",
        "rust" => extension == "rs",
        "c" => extension == "c",
        "cpp" => matches!(extension, "cpp" | "cc" | "cxx"),
        "csharp" => extension == "cs",
        "kotlin" => matches!(extension, "kt" | "kts"),
        "dart" => extension == "dart",
        "swift" => extension == "swift",
        "scala" => matches!(extension, "scala" | "sc"),
        "zig" => extension == "zig",
        "php" => extension == "php",
        "vbnet" => extension == "vb",
        "objective-c" => matches!(extension, "m" | "mm"),
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Public data types
// ---------------------------------------------------------------------------

/// Stable canonical file category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SourceFileKind {
    /// Source of a language with a wired semantic frontend.
    SupportedSource,
    /// Source whose language is identified but has no wired frontend.
    IdentifiedOnlySource,
    /// Project/build manifest (`package.json`, `go.mod`, `pom.xml`, ...).
    Manifest,
    /// Lockfile or other dependency metadata.
    Lockfile,
    /// Configuration file (`tsconfig.json`, `.eslintrc`, Dockerfile, ...).
    Configuration,
    /// Asset or resource (image, font, media, archive, data blob).
    Asset,
    /// Documentation or prose.
    Documentation,
    /// Test or fixture file.
    TestFixture,
    /// Generated or build artifact (`.d.ts`, `*.min.js`, `dist/`, ...).
    Generated,
    /// Vendored/third-party source.
    Vendored,
    /// Secret or otherwise sensitive file. Never copied or selected.
    Secret,
    /// Ignored/excluded file (editor or OS junk).
    Ignored,
    /// No classification evidence.
    Unknown,
}

impl SourceFileKind {
    pub fn id(self) -> &'static str {
        match self {
            Self::SupportedSource => "supported-source",
            Self::IdentifiedOnlySource => "identified-only-source",
            Self::Manifest => "manifest",
            Self::Lockfile => "lockfile",
            Self::Configuration => "configuration",
            Self::Asset => "asset",
            Self::Documentation => "documentation",
            Self::TestFixture => "test-fixture",
            Self::Generated => "generated",
            Self::Vendored => "vendored",
            Self::Secret => "secret",
            Self::Ignored => "ignored",
            Self::Unknown => "unknown",
        }
    }
}

/// Whether a file's bytes were valid UTF-8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodingStatus {
    Utf8,
    NonUtf8,
    /// Not checked (file too large, or content deliberately not read).
    NotChecked,
}

impl EncodingStatus {
    pub fn id(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::NonUtf8 => "non-utf-8",
            Self::NotChecked => "not-checked",
        }
    }
}

/// Canonical project root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRoot {
    /// Canonical absolute path with forward slashes.
    pub path: String,
    /// Final path component.
    pub name: String,
}

/// One manifest that established or supports a component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestEvidence {
    pub manifest: String,
    pub ecosystem: String,
    /// package, workspace, project, module, ...
    pub kind: String,
    pub package: Option<String>,
    pub version: Option<String>,
    /// The manifest declares workspace members.
    pub workspace: bool,
    /// The manifest parsed successfully (false: name-only evidence).
    pub parsed: bool,
    pub confidence: u8,
}

/// One directed dependency between components.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentDependencyEdge {
    pub from: String,
    pub to: String,
    /// Declared dependency name or the local reference kind.
    pub dependency: String,
    /// `local`, `workspace` or `containment`.
    pub kind: String,
}

/// One project/package boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceComponent {
    pub id: String,
    pub name: String,
    /// `repository`, `workspace`, `npm`, `cargo`, `python`, `go`, ...
    pub kind: String,
    /// Project-relative directory; empty for the repository root.
    pub root: String,
    pub parent_id: Option<String>,
    /// Declared by a workspace manifest of an ancestor component.
    pub workspace_member: bool,
    pub language_groups: Vec<String>,
    pub manifest_evidence: Vec<ManifestEvidence>,
    pub dependencies: Vec<ComponentDependencyEdge>,
}

/// One canonical language within one component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageGroup {
    pub id: String,
    pub language: String,
    pub semantic_profile: String,
    /// Source file IDs, sorted.
    pub files: Vec<String>,
    pub component_ids: Vec<String>,
    /// `SEMANTIC`, `PARTIAL` or `IDENTIFIED`.
    pub frontend_status: String,
    /// Manifests that establish this language in the component.
    pub manifest_roots: Vec<String>,
}

/// One discovered path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFileRecord {
    pub id: String,
    pub relative_path: String,
    pub language: Option<String>,
    pub component_id: Option<String>,
    pub group_id: Option<String>,
    pub kind: SourceFileKind,
    pub size_bytes: u64,
    /// SHA-256 of the full content, when it was hashed.
    pub content_digest: Option<String>,
    pub encoding_status: EncodingStatus,
    pub classification_evidence: Vec<Evidence>,
    /// Eligible for conversion through its language's wired frontend.
    pub translatable: bool,
}

/// Component graph of a project tree.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectGraph {
    /// Component IDs, sorted.
    pub component_ids: Vec<String>,
    pub edges: Vec<ProjectGraphEdge>,
}

/// One graph edge: containment or a dependency between components.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectGraphEdge {
    pub from: String,
    pub to: String,
    /// `contains`, `depends-on`.
    pub kind: String,
    /// Dependency name for `depends-on` edges.
    pub label: Option<String>,
}

/// One declared dependency from a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDependencyRecord {
    pub id: String,
    /// npm, cargo, python, go, maven, gradle, dart, nuget, swift, ...
    pub ecosystem: String,
    pub name: String,
    pub requirement: Option<String>,
    /// runtime, dev, build, peer, optional, indirect or workspace.
    pub kind: String,
    /// registry, path, workspace, git or unknown.
    pub source: String,
    pub manifest: String,
    pub component_id: Option<String>,
    pub resolved_version: Option<String>,
}

/// One external API/contract artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalContractRecord {
    pub id: String,
    pub path: String,
    /// openapi, asyncapi, protobuf, graphql, wsdl, xml-schema, avro-schema, thrift.
    pub kind: String,
    pub title: Option<String>,
    pub version: Option<String>,
    pub confidence: u8,
}

/// The complete source inventory of a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSourceInventory {
    pub schema_version: u32,
    pub project_root: ProjectRoot,
    pub components: Vec<SourceComponent>,
    pub language_groups: Vec<LanguageGroup>,
    pub files: Vec<SourceFileRecord>,
    pub project_graph: ProjectGraph,
    pub dependencies: Vec<ProjectDependencyRecord>,
    pub contracts: Vec<ExternalContractRecord>,
    pub diagnostics: Vec<Diagnostic>,
    pub fingerprint: String,
}

impl ProjectSourceInventory {
    pub fn component(&self, id: &str) -> Option<&SourceComponent> {
        self.components.iter().find(|component| component.id == id)
    }

    pub fn language_group(&self, id: &str) -> Option<&LanguageGroup> {
        self.language_groups.iter().find(|group| group.id == id)
    }

    pub fn file(&self, relative_path: &str) -> Option<&SourceFileRecord> {
        self.files
            .iter()
            .find(|file| file.relative_path == relative_path)
    }

    /// Sorted canonical IDs of every language with at least one group.
    pub fn language_ids(&self) -> Vec<String> {
        let mut languages = self
            .language_groups
            .iter()
            .map(|group| group.language.clone())
            .collect::<Vec<_>>();
        languages.sort();
        languages.dedup();
        languages
    }

    /// Bounded JSON view for CLI/MCP adapters.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "schema_version": self.schema_version,
            "project_root": { "path": self.project_root.path, "name": self.project_root.name },
            "fingerprint": self.fingerprint,
            "components": self.components.iter().map(|component| serde_json::json!({
                "id": component.id,
                "name": component.name,
                "kind": component.kind,
                "root": component.root,
                "parent_id": component.parent_id,
                "workspace_member": component.workspace_member,
                "language_groups": component.language_groups,
                "manifest_evidence": component.manifest_evidence.iter().map(|evidence| serde_json::json!({
                    "manifest": evidence.manifest,
                    "ecosystem": evidence.ecosystem,
                    "kind": evidence.kind,
                    "package": evidence.package,
                    "version": evidence.version,
                    "workspace": evidence.workspace,
                    "parsed": evidence.parsed,
                    "confidence": evidence.confidence,
                })).collect::<Vec<_>>(),
                "dependencies": component.dependencies.iter().map(|edge| serde_json::json!({
                    "from": edge.from, "to": edge.to, "dependency": edge.dependency, "kind": edge.kind,
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "language_groups": self.language_groups.iter().map(|group| serde_json::json!({
                "id": group.id,
                "language": group.language,
                "semantic_profile": group.semantic_profile,
                "frontend_status": group.frontend_status,
                "component_ids": group.component_ids,
                "manifest_roots": group.manifest_roots,
                "files": group.files,
            })).collect::<Vec<_>>(),
            "files": self.files.iter().map(|file| serde_json::json!({
                "id": file.id,
                "relative_path": file.relative_path,
                "language": file.language,
                "component_id": file.component_id,
                "group_id": file.group_id,
                "kind": file.kind.id(),
                "size_bytes": file.size_bytes,
                "content_digest": file.content_digest,
                "encoding_status": file.encoding_status.id(),
                "translatable": file.translatable,
                "classification_evidence": file.classification_evidence.iter().map(|evidence| serde_json::json!({
                    "kind": evidence.kind, "value": evidence.value, "path": evidence.path, "confidence": evidence.confidence,
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "project_graph": {
                "component_ids": self.project_graph.component_ids,
                "edges": self.project_graph.edges.iter().map(|edge| serde_json::json!({
                    "from": edge.from, "to": edge.to, "kind": edge.kind, "label": edge.label,
                })).collect::<Vec<_>>(),
            },
            "dependencies": self.dependencies.iter().map(|dependency| serde_json::json!({
                "id": dependency.id,
                "ecosystem": dependency.ecosystem,
                "name": dependency.name,
                "requirement": dependency.requirement,
                "kind": dependency.kind,
                "source": dependency.source,
                "manifest": dependency.manifest,
                "component_id": dependency.component_id,
                "resolved_version": dependency.resolved_version,
            })).collect::<Vec<_>>(),
            "contracts": self.contracts.iter().map(|contract| serde_json::json!({
                "id": contract.id, "path": contract.path, "kind": contract.kind,
                "title": contract.title, "version": contract.version, "confidence": contract.confidence,
            })).collect::<Vec<_>>(),
            "diagnostics": self.diagnostics.iter().map(|diagnostic| serde_json::json!({
                "code": diagnostic.code,
                "severity": diagnostic.severity,
                "stage": diagnostic.stage,
                "message": diagnostic.message,
                "remediation": diagnostic.remediation,
            })).collect::<Vec<_>>(),
        })
    }
}

// ---------------------------------------------------------------------------
// Selection model
// ---------------------------------------------------------------------------

/// Typed source selection request.
///
/// Normalization/precedence policy:
///
/// - exactly one selector variant per request; selectors never union
///   implicitly;
/// - `IncludeExcludePaths`: an empty include list means every convertible
///   file, and exclude always wins over include;
/// - `ExplicitFiles`: each file must exist in the inventory and be
///   convertible; a file filtered out by another selector is an error, never
///   a silent drop;
/// - language and component IDs must be known, duplicate or empty selectors
///   are rejected;
/// - a selection that resolves to no convertible file is an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceSelection {
    /// Every convertible file in the project.
    AllSupported,
    /// Files under the listed component IDs.
    ComponentIds(Vec<String>),
    /// Files of the listed canonical language IDs.
    LanguageIds(Vec<String>),
    /// Glob patterns over project-relative paths.
    IncludeExcludePaths {
        include: Vec<String>,
        exclude: Vec<String>,
    },
    /// Exact project-relative paths.
    ExplicitFiles(Vec<String>),
}

impl SourceSelection {
    pub fn to_request(&self) -> SelectionRequest {
        match self {
            Self::AllSupported => SelectionRequest::default(),
            Self::ComponentIds(ids) => SelectionRequest {
                components: ids.clone(),
                ..SelectionRequest::default()
            },
            Self::LanguageIds(ids) => SelectionRequest {
                languages: ids.clone(),
                ..SelectionRequest::default()
            },
            Self::IncludeExcludePaths { include, exclude } => SelectionRequest {
                include: include.clone(),
                exclude: exclude.clone(),
                ..SelectionRequest::default()
            },
            Self::ExplicitFiles(files) => SelectionRequest {
                files: files.clone(),
                ..SelectionRequest::default()
            },
        }
    }

    pub fn resolve(
        &self,
        inventory: &ProjectSourceInventory,
    ) -> Result<SelectionResolution, ProjectError> {
        self.to_request().resolve(inventory)
    }
}

/// Combined selector form. Positive filters intersect; excludes always win.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelectionRequest {
    pub components: Vec<String>,
    pub languages: Vec<String>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub files: Vec<String>,
}

/// The files a selection actually selects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionResolution {
    /// Source file IDs, sorted.
    pub selected_files: Vec<String>,
    /// Project-relative paths, sorted.
    pub selected_paths: Vec<String>,
    /// Language group IDs with at least one selected file, sorted.
    pub language_groups: Vec<String>,
    /// Canonical language IDs, sorted.
    pub languages: Vec<String>,
    /// Component IDs, sorted.
    pub components: Vec<String>,
}

impl SelectionRequest {
    /// Resolve against an inventory.
    ///
    /// The base set is every convertible file, or exactly `files` when that
    /// list is non-empty. Component and language filters intersect; include
    /// patterns union within themselves; exclude patterns always remove.
    pub fn resolve(
        &self,
        inventory: &ProjectSourceInventory,
    ) -> Result<SelectionResolution, ProjectError> {
        let components = validate_unique_selector_ids(&self.components, "component")?;
        for component in &components {
            if inventory.component(component).is_none() {
                return Err(ProjectError::Unsupported(format!(
                    "unknown component selector: {component}"
                )));
            }
        }
        let mut languages = BTreeSet::new();
        for language in &self.languages {
            let canonical = canonical_language_id(language).ok_or_else(|| {
                ProjectError::Unsupported(format!("unknown source language ID: {language}"))
            })?;
            if !languages.insert(canonical) {
                return Err(ProjectError::Unsupported(format!(
                    "duplicate language selector: {language}"
                )));
            }
        }
        let include = self
            .include
            .iter()
            .map(|pattern| validate_selection_pattern(pattern))
            .collect::<Result<Vec<_>, _>>()?;
        let exclude = self
            .exclude
            .iter()
            .map(|pattern| validate_selection_pattern(pattern))
            .collect::<Result<Vec<_>, _>>()?;
        let explicit = self
            .files
            .iter()
            .map(|path| validate_explicit_file(inventory, path))
            .collect::<Result<Vec<_>, _>>()?;
        if explicit.iter().collect::<BTreeSet<_>>().len() != explicit.len() {
            return Err(ProjectError::Unsupported(
                "duplicate explicit file selector".to_string(),
            ));
        }

        let base = if explicit.is_empty() {
            // Files with a PARTIAL frontend (JSDoc-typed JavaScript) are not
            // convertible by default because inventory cannot prove a file
            // is inside the subset. When such a language is explicitly
            // selected, include its files and let the frontend decide: it
            // converts typed input and refuses untyped input with a
            // diagnostic instead of the language being silently dropped.
            inventory
                .files
                .iter()
                .filter(|file| {
                    file.translatable
                        || (matches!(
                            file.kind,
                            SourceFileKind::IdentifiedOnlySource | SourceFileKind::TestFixture
                        ) && file.language.as_deref().is_some_and(|language| {
                            languages.contains(language)
                                && frontend_status(language) == STATUS_PARTIAL
                        }))
                })
                .collect::<Vec<_>>()
        } else {
            let mut base = Vec::new();
            for path in &explicit {
                let file = inventory.file(path).ok_or_else(|| {
                    ProjectError::Unsupported(format!(
                        "selected file is not in the inventory: {path}"
                    ))
                })?;
                base.push(file);
            }
            base
        };

        let explicit_set = explicit.iter().collect::<BTreeSet<_>>();
        let mut selected = Vec::new();
        for file in base {
            let component_ok = components.is_empty()
                || components.contains(&file.component_id.as_deref().unwrap_or(""));
            let language_ok = languages.is_empty()
                || file
                    .language
                    .as_deref()
                    .is_some_and(|language| languages.contains(&language));
            let include_ok = include.is_empty()
                || include
                    .iter()
                    .any(|pattern| workspace_path_matches(pattern, &file.relative_path));
            let exclude_hit = exclude
                .iter()
                .any(|pattern| workspace_path_matches(pattern, &file.relative_path));
            if !(component_ok && language_ok && include_ok) || exclude_hit {
                if explicit_set.contains(&file.relative_path) {
                    return Err(ProjectError::Unsupported(format!(
                        "explicitly selected file `{}` is filtered out by another selector",
                        file.relative_path
                    )));
                }
                continue;
            }
            selected.push(file);
        }

        if selected.is_empty() {
            return Err(ProjectError::Unsupported(
                "the source selection resolved to no convertible files".to_string(),
            ));
        }

        let mut selected_files = selected
            .iter()
            .map(|file| file.id.clone())
            .collect::<Vec<_>>();
        let mut selected_paths = selected
            .iter()
            .map(|file| file.relative_path.clone())
            .collect::<Vec<_>>();
        let mut language_groups = selected
            .iter()
            .filter_map(|file| file.group_id.clone())
            .collect::<Vec<_>>();
        let mut resolved_languages = selected
            .iter()
            .filter_map(|file| file.language.clone())
            .collect::<Vec<_>>();
        let mut resolved_components = selected
            .iter()
            .filter_map(|file| file.component_id.clone())
            .collect::<Vec<_>>();
        for values in [
            &mut selected_files,
            &mut selected_paths,
            &mut language_groups,
            &mut resolved_languages,
            &mut resolved_components,
        ] {
            values.sort();
            values.dedup();
        }
        Ok(SelectionResolution {
            selected_files,
            selected_paths,
            language_groups,
            languages: resolved_languages,
            components: resolved_components,
        })
    }
}

fn validate_unique_selector_ids<'a>(
    values: &'a [String],
    what: &str,
) -> Result<BTreeSet<&'a str>, ProjectError> {
    let mut deduplicated = BTreeSet::new();
    for value in values {
        let value = value.trim();
        if value.is_empty() {
            return Err(ProjectError::Unsupported(format!("empty {what} selector")));
        }
        if !deduplicated.insert(value) {
            return Err(ProjectError::Unsupported(format!(
                "duplicate {what} selector: {value}"
            )));
        }
    }
    Ok(deduplicated)
}

/// Validate one selection path pattern.
///
/// Only project-relative patterns with `/` separators and `*`, `**`, `?`
/// wildcards are accepted. Absolute paths, drive prefixes, `.`/`..` segments,
/// backslashes and brace/bracket character classes are rejected.
fn validate_selection_pattern(pattern: &str) -> Result<String, ProjectError> {
    let normalized = pattern.trim().replace('\\', "/");
    if normalized.is_empty() {
        return Err(ProjectError::Unsupported(
            "empty selection path pattern".to_string(),
        ));
    }
    if normalized.len() > MAX_SELECTION_PATTERN_BYTES
        || normalized.split('/').count() > MAX_SELECTION_PATTERN_SEGMENTS
    {
        return Err(ProjectError::Unsupported(
            "selection path pattern exceeds the supported complexity limit".to_string(),
        ));
    }
    if normalized.starts_with('/')
        || normalized
            .get(1..2)
            .is_some_and(|second| second == ":" && normalized.as_bytes()[0].is_ascii_alphabetic())
        || normalized
            .split('/')
            .any(|segment| matches!(segment, "." | ".."))
    {
        return Err(ProjectError::UnsafePath);
    }
    if normalized
        .chars()
        .any(|character| matches!(character, '[' | ']' | '{' | '}'))
    {
        return Err(ProjectError::Unsupported(format!(
            "unsupported selection glob syntax in pattern: {normalized}"
        )));
    }
    Ok(normalized)
}

/// Validate one explicit file selector against the inventory.
fn validate_explicit_file(
    inventory: &ProjectSourceInventory,
    path: &str,
) -> Result<String, ProjectError> {
    let normalized = path.trim().replace('\\', "/");
    if normalized.is_empty() {
        return Err(ProjectError::Unsupported(
            "empty explicit file selector".to_string(),
        ));
    }
    if normalized.contains('*') || normalized.contains('?') {
        return Err(ProjectError::Unsupported(format!(
            "explicit file selector must be a literal path: {normalized}"
        )));
    }
    if normalized.starts_with('/')
        || normalized
            .get(1..2)
            .is_some_and(|second| second == ":" && normalized.as_bytes()[0].is_ascii_alphabetic())
        || normalized
            .split('/')
            .any(|segment| matches!(segment, "." | ".."))
    {
        return Err(ProjectError::UnsafePath);
    }
    if let Some(file) = inventory.file(&normalized) {
        // Convertibility is checked here, not assumed from presence.
        if !file.translatable {
            return Err(ProjectError::Unsupported(format!(
                "selected file `{normalized}` is not convertible source ({})",
                file.kind.id()
            )));
        }
        return Ok(normalized);
    }
    let case_insensitive = inventory
        .files
        .iter()
        .filter(|file| file.relative_path.eq_ignore_ascii_case(&normalized))
        .map(|file| file.relative_path.as_str())
        .collect::<Vec<_>>();
    match case_insensitive.as_slice() {
        [] => Err(ProjectError::Unsupported(format!(
            "selected file is not in the inventory: {normalized}"
        ))),
        [unique] => Err(ProjectError::Unsupported(format!(
            "selected file `{normalized}` does not match the recorded case; did you mean `{unique}`?"
        ))),
        many => Err(ProjectError::Unsupported(format!(
            "selected file `{normalized}` is ambiguous under case-insensitive matching: {}",
            many.join(", ")
        ))),
    }
}

// ---------------------------------------------------------------------------
// Options and entry points
// ---------------------------------------------------------------------------

/// Inventory options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InventoryOptions {
    /// Language overrides for ambiguous extensions, keyed by lowercase
    /// extension without the dot (for example `h` -> `cpp`).
    pub extension_overrides: BTreeMap<String, String>,
}

impl InventoryOptions {
    /// Add one extension override, rejecting empty keys or values.
    pub fn with_extension_override(
        mut self,
        extension: &str,
        language: &str,
    ) -> Result<Self, ProjectError> {
        let extension = extension
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        let language = language.trim().to_ascii_lowercase();
        if extension.is_empty() || canonical_language_id(&language).is_none() {
            return Err(ProjectError::Unsupported(format!(
                "extension override `{extension}` -> `{language}` is not a canonical language ID"
            )));
        }
        self.extension_overrides.insert(extension, language);
        Ok(self)
    }
}

/// Read the typed multi-language source inventory of a project.
pub fn read_project_inventory(path: &Path) -> Result<ProjectSourceInventory, ProjectError> {
    read_project_inventory_with_options(path, &InventoryOptions::default())
}

/// Read the inventory with explicit options (ambiguous-extension overrides).
pub fn read_project_inventory_with_options(
    path: &Path,
    options: &InventoryOptions,
) -> Result<ProjectSourceInventory, ProjectError> {
    let root = canonicalize_root(path)?;
    let mut builder = InventoryBuilder::new(root, options.clone());
    let raw_files = builder.discover_files()?;
    builder.classify_files(&raw_files);
    builder.parse_manifests(&raw_files);
    builder.build_components()?;
    builder.assign_components();
    builder.build_language_groups();
    builder.finalize()
}

/// Read convertible sources for an explicit selection.
///
/// `AllSupported` is exactly [`crate::read_module_sources`]: the existing
/// single-language behavior is preserved byte for byte. Any other selection is
/// resolved against the inventory and must resolve to exactly one language
/// group whose frontend is wired; the files read are then restricted to the
/// selected paths.
pub fn read_module_sources_for_selection(
    path: &Path,
    selection: &SourceSelection,
) -> Result<crate::ProjectSources, ProjectError> {
    if matches!(selection, SourceSelection::AllSupported) {
        return crate::read_module_sources(path);
    }
    let inventory = read_project_inventory(path)?;
    let resolution = selection.resolve(&inventory)?;
    if resolution.language_groups.len() != 1 {
        return Err(ProjectError::Unsupported(format!(
            "a module conversion needs exactly one source language group; the selection resolved to {} ({})",
            resolution.language_groups.len(),
            resolution.language_groups.join(", ")
        )));
    }
    let group_id = &resolution.language_groups[0];
    let group = inventory.language_group(group_id).ok_or_else(|| {
        ProjectError::Scan(format!(
            "selection referenced a missing language group: {group_id}"
        ))
    })?;
    if group.frontend_status != STATUS_SEMANTIC {
        return Err(ProjectError::Unsupported(format!(
            "the `{}` frontend is {}, not a wired semantic frontend",
            group.language, group.frontend_status
        )));
    }
    let language = crate::SourceLanguage::from_id(&group.language).ok_or_else(|| {
        ProjectError::Unsupported(format!(
            "source language `{}` has no module frontend",
            group.language
        ))
    })?;
    let read = match language {
        crate::SourceLanguage::TypeScript => crate::read_typescript_sources(path)?,
        crate::SourceLanguage::Python => crate::read_python_sources(path)?,
        crate::SourceLanguage::Go => crate::read_go_sources(path)?,
        crate::SourceLanguage::Java => crate::read_java_sources(path)?,
        crate::SourceLanguage::Rust => crate::read_rust_sources(path)?,
        crate::SourceLanguage::C => crate::read_c_sources(path)?,
        crate::SourceLanguage::Cpp => crate::read_cpp_sources(path)?,
        crate::SourceLanguage::CSharp => crate::read_csharp_sources(path)?,
        crate::SourceLanguage::Kotlin => crate::read_kotlin_sources(path)?,
        crate::SourceLanguage::Dart => crate::read_dart_sources(path)?,
        crate::SourceLanguage::Swift => crate::read_swift_sources(path)?,
        crate::SourceLanguage::Scala => crate::read_scala_sources(path)?,
        crate::SourceLanguage::Zig => crate::read_zig_sources(path)?,
        crate::SourceLanguage::Php => crate::read_php_sources(path)?,
        crate::SourceLanguage::VBNet => crate::read_vbnet_sources(path)?,
        crate::SourceLanguage::ObjectiveC => crate::read_objc_sources(path)?,
    };
    let selected = resolution
        .selected_paths
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    let filtered = read
        .into_iter()
        .filter(|(relative, _)| selected.contains(relative.as_str()))
        .collect::<Vec<_>>();
    if filtered.is_empty() {
        return Err(ProjectError::Scan(format!(
            "the selection resolved to files the {} frontend does not read",
            language.id()
        )));
    }
    Ok((language, filtered))
}

// ---------------------------------------------------------------------------
// Internal raw data
// ---------------------------------------------------------------------------

struct RawFile {
    relative: String,
    absolute: PathBuf,
    size: u64,
}

#[derive(Debug, Clone)]
struct ManifestDescriptor {
    ecosystem: &'static str,
    kind: &'static str,
    component: bool,
    workspace: bool,
    lockfile: bool,
}

impl ManifestDescriptor {
    fn manifest(ecosystem: &'static str, kind: &'static str) -> Self {
        Self {
            ecosystem,
            kind,
            component: false,
            workspace: false,
            lockfile: false,
        }
    }

    fn component(mut self) -> Self {
        self.component = true;
        self
    }

    fn workspace(mut self) -> Self {
        self.workspace = true;
        self
    }

    fn lockfile(ecosystem: &'static str, kind: &'static str) -> Self {
        Self {
            ecosystem,
            kind,
            component: false,
            workspace: false,
            lockfile: true,
        }
    }
}

#[derive(Debug, Clone)]
struct ManifestFacts {
    path: String,
    ecosystem: String,
    kind: String,
    package: Option<String>,
    version: Option<String>,
    workspace: bool,
    component: bool,
    parsed: bool,
}

struct PathClassification {
    kind: SourceFileKind,
    language: Option<String>,
    evidence: Vec<Evidence>,
    contract: Option<&'static str>,
}

struct InventoryBuilder {
    root: PathBuf,
    options: InventoryOptions,
    files: Vec<SourceFileRecord>,
    manifests: Vec<ManifestFacts>,
    components: Vec<SourceComponent>,
    language_groups: Vec<LanguageGroup>,
    workspace_patterns: Vec<WorkspacePattern>,
    package_names: BTreeMap<String, BTreeSet<String>>,
    dependencies: BTreeMap<String, ProjectDependencyRecord>,
    contracts: Vec<ExternalContractRecord>,
    local_paths: Vec<(String, String, String)>,
    workspace_package_dependencies: Vec<(String, String)>,
    diagnostics: Vec<Diagnostic>,
    suppressed_diagnostics: usize,
}

impl InventoryBuilder {
    fn new(root: PathBuf, options: InventoryOptions) -> Self {
        Self {
            root,
            options,
            files: Vec::new(),
            manifests: Vec::new(),
            components: Vec::new(),
            language_groups: Vec::new(),
            workspace_patterns: Vec::new(),
            package_names: BTreeMap::new(),
            dependencies: BTreeMap::new(),
            contracts: Vec::new(),
            local_paths: Vec::new(),
            workspace_package_dependencies: Vec::new(),
            diagnostics: Vec::new(),
            suppressed_diagnostics: 0,
        }
    }

    fn report(&mut self, severity: Severity, code: &str, message: impl Into<String>) {
        if self.diagnostics.len() >= MAX_INVENTORY_DIAGNOSTICS {
            self.suppressed_diagnostics += 1;
            return;
        }
        self.diagnostics.push(Diagnostic {
            code: code.to_string(),
            severity,
            stage: "project-inventory".to_string(),
            message: message.into(),
            remediation: None,
        });
    }

    // -- discovery ---------------------------------------------------------

    fn discover_files(&mut self) -> Result<Vec<RawFile>, ProjectError> {
        let mut files = Vec::new();
        let mut entries = 0usize;
        let mut pruned = BTreeSet::new();
        let mut symlinks = 0usize;
        let mut non_utf8_paths = 0usize;
        let walker = WalkDir::new(&self.root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| {
                if entry.depth() == 0 || !entry.file_type().is_dir() {
                    return true;
                }
                let Some(name) = entry.file_name().to_str() else {
                    return true;
                };
                if is_pruned_directory(name) {
                    if pruned.len() < MAX_PRUNED_DIRECTORY_NOTES {
                        pruned.insert(name.to_string());
                    }
                    return false;
                }
                true
            });
        for entry in walker {
            entries += 1;
            if entries > MAX_INVENTORY_ENTRIES {
                return Err(ProjectError::Scan(format!(
                    "project inventory exceeds the {MAX_INVENTORY_ENTRIES} directory-entry scan limit"
                )));
            }
            let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
            if entry.file_type().is_symlink() {
                symlinks += 1;
                continue;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let metadata = entry
                .metadata()
                .map_err(|error| ProjectError::Scan(error.to_string()))?;
            let relative = entry
                .path()
                .strip_prefix(&self.root)
                .unwrap_or(entry.path());
            let relative = match relative.to_str() {
                Some(relative) => relative.replace('\\', "/"),
                None => {
                    non_utf8_paths += 1;
                    relative.to_string_lossy().replace('\\', "/")
                }
            };
            files.push(RawFile {
                relative,
                absolute: entry.path().to_path_buf(),
                size: metadata.len(),
            });
        }
        files.sort_by(|left, right| left.relative.cmp(&right.relative));
        for directory in pruned {
            self.report(
                Severity::Info,
                "pruned-directory",
                format!("dependency/build directory `{directory}` was not scanned"),
            );
        }
        if symlinks > 0 {
            self.report(
                Severity::Warning,
                "symlink-skipped",
                format!("{symlinks} symlink(s) were skipped; symlinks are never followed"),
            );
        }
        if non_utf8_paths > 0 {
            self.report(
                Severity::Warning,
                "non-utf8-path",
                format!("{non_utf8_paths} path(s) are not valid UTF-8 and were recorded lossily"),
            );
        }
        Ok(files)
    }

    // -- classification ----------------------------------------------------

    fn classify_files(&mut self, raw_files: &[RawFile]) {
        let mut seen_case_folded = BTreeMap::<String, String>::new();
        for raw in raw_files {
            let classification = classify_path(&raw.relative, &self.options);
            let (content_digest, encoding_status) = if matches!(
                classification.kind,
                SourceFileKind::Secret | SourceFileKind::Ignored
            ) {
                (None, EncodingStatus::NotChecked)
            } else {
                match read_digest(&raw.absolute, raw.size) {
                    Ok(result) => result,
                    Err(error) => {
                        self.report(
                            Severity::Warning,
                            "unreadable-file",
                            format!("{}: {error}", raw.relative),
                        );
                        (None, EncodingStatus::NotChecked)
                    }
                }
            };
            let folded = raw.relative.to_ascii_lowercase();
            if let Some(previous) = seen_case_folded.insert(folded, raw.relative.clone()) {
                self.report(
                    Severity::Warning,
                    "case-collision",
                    format!(
                        "`{}` and `{}` differ only by case; both are recorded exactly",
                        previous, raw.relative
                    ),
                );
            }
            self.files.push(SourceFileRecord {
                id: file_id(&raw.relative),
                relative_path: raw.relative.clone(),
                language: classification.language,
                component_id: None,
                group_id: None,
                kind: classification.kind,
                size_bytes: raw.size,
                content_digest,
                encoding_status,
                classification_evidence: classification.evidence,
                translatable: false,
            });
            if let Some(kind) = classification.contract {
                self.contracts.push(ExternalContractRecord {
                    id: format!("contract:{}", raw.relative),
                    path: raw.relative.clone(),
                    kind: kind.to_string(),
                    title: None,
                    version: None,
                    confidence: 80,
                });
            }
        }
    }

    // -- manifests ---------------------------------------------------------

    fn parse_manifests(&mut self, raw_files: &[RawFile]) {
        // `classify_files` pushes exactly one record per raw file, in the same
        // sorted order, so this pass is linear instead of a search per file.
        for (index, raw) in raw_files.iter().enumerate() {
            let Some(descriptor) = manifest_descriptor(&file_name_lower(&raw.relative)) else {
                continue;
            };
            let kind = self.files[index].kind;
            // Manifests inside fixtures, vendored trees or generated output
            // are classified but never establish project boundaries.
            if !matches!(kind, SourceFileKind::Manifest | SourceFileKind::Lockfile) {
                continue;
            }
            self.parse_manifest(raw, &descriptor);
        }
    }

    fn parse_manifest(&mut self, raw: &RawFile, descriptor: &ManifestDescriptor) {
        if descriptor.lockfile {
            // Lockfiles are recorded as dependency metadata; parsing every
            // lockfile format here would duplicate the manifest inventory.
            return;
        }
        let relative = raw.relative.clone();
        let lower = file_name_lower(&relative);
        let mut facts = ManifestFacts {
            path: relative.clone(),
            ecosystem: descriptor.ecosystem.to_string(),
            kind: descriptor.kind.to_string(),
            package: None,
            version: None,
            workspace: descriptor.workspace,
            component: descriptor.component,
            parsed: false,
        };
        let outcome = match lower.as_str() {
            "package.json" => self.parse_package_json(&relative, raw, &mut facts),
            "pnpm-workspace.yaml" => self.parse_pnpm_workspace(&relative, raw, &mut facts),
            "cargo.toml" => self.parse_cargo_manifest(&relative, raw, &mut facts),
            "pyproject.toml" => self.parse_pyproject(&relative, raw, &mut facts),
            "go.mod" => self.parse_go_manifest(&relative, raw, &mut facts),
            "go.work" => self.parse_go_workspace(&relative, raw, &mut facts),
            "pom.xml" => self.parse_maven_manifest(&relative, raw, &mut facts),
            "build.gradle" | "build.gradle.kts" | "settings.gradle" | "settings.gradle.kts" => {
                self.parse_gradle_manifest(&relative, raw, &mut facts)
            }
            "package.swift" => self.parse_swift_manifest(&relative, raw, &mut facts),
            "cmakelists.txt" => self.parse_cmake_manifest(&relative, raw, &mut facts),
            "meson.build" => {
                // Readable but not parsed further: meson has no dependency
                // extraction in this milestone.
                if self.read_manifest_text(&relative, raw).is_some() {
                    facts.parsed = true;
                }
                Ok(())
            }
            "pubspec.yaml" => self.parse_pubspec_manifest(&relative, raw, &mut facts),
            "directory.packages.props" => self.parse_dotnet_manifest(&relative, raw, &mut facts),
            "composer.json" => self.parse_composer_manifest(&relative, raw, &mut facts),
            _ if lower.ends_with(".csproj")
                || lower.ends_with(".fsproj")
                || lower.ends_with(".vbproj") =>
            {
                self.parse_dotnet_manifest(&relative, raw, &mut facts)
            }
            _ if lower.ends_with(".sln") => {
                self.parse_solution_manifest(&relative, raw, &mut facts)
            }
            _ if lower.starts_with("requirements")
                && (lower.ends_with(".txt") || lower.ends_with(".in")) =>
            {
                self.parse_requirements(&relative, raw, &mut facts)
            }
            "constraints.txt" => self.parse_requirements(&relative, raw, &mut facts),
            _ => Ok(()),
        };
        if let Err(error) = outcome {
            self.report(
                Severity::Error,
                "malformed-manifest",
                format!("{relative}: {error}"),
            );
        }
        self.manifests.push(facts);
    }

    fn read_manifest_text(&mut self, relative: &str, raw: &RawFile) -> Option<String> {
        if raw.size > MAX_INVENTORY_TEXT_BYTES {
            self.report(
                Severity::Error,
                "oversized-manifest",
                format!("{relative}: manifest exceeds the {MAX_INVENTORY_TEXT_BYTES}-byte limit"),
            );
            return None;
        }
        match fs::read_to_string(&raw.absolute) {
            Ok(text) => Some(text),
            Err(error) => {
                self.report(
                    Severity::Error,
                    "unreadable-manifest",
                    format!("{relative}: {error}"),
                );
                None
            }
        }
    }

    fn parse_package_json(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|error| ProjectError::Scan(format!("invalid package manifest: {error}")))?;
        facts.parsed = true;
        let Some(object) = value.as_object() else {
            return Err(ProjectError::Scan(
                "package manifest must be a JSON object".to_string(),
            ));
        };
        if let Some(name) = object.get("name").and_then(serde_json::Value::as_str) {
            facts.package = Some(name.to_string());
            self.package_names
                .entry(name.to_string())
                .or_default()
                .insert(relative.to_string());
        }
        facts.version = object
            .get("version")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        if let Some(workspaces) = object.get("workspaces") {
            let packages = workspaces.as_array().or_else(|| {
                workspaces
                    .get("packages")
                    .and_then(serde_json::Value::as_array)
            });
            if let Some(packages) = packages {
                let base = workspace_manifest_base(relative);
                for package in packages.iter().filter_map(serde_json::Value::as_str) {
                    let (excluded, pattern) = package
                        .strip_prefix('!')
                        .map_or((false, package), |pattern| (true, pattern));
                    self.push_workspace_pattern(relative, &base, pattern, excluded);
                }
            }
        }
        for (section, kind) in [
            ("dependencies", "runtime"),
            ("devDependencies", "dev"),
            ("peerDependencies", "peer"),
            ("optionalDependencies", "optional"),
        ] {
            let Some(entries) = object.get(section).and_then(serde_json::Value::as_object) else {
                continue;
            };
            for (name, specification) in entries {
                let requirement = specification.as_str().map(str::to_string);
                let mut source = "registry";
                if let Some(specification) = &requirement {
                    if specification.starts_with("workspace:") {
                        source = "workspace";
                        self.workspace_package_dependencies
                            .push((relative.to_string(), name.clone()));
                    } else if specification.starts_with("git")
                        || specification.starts_with("github:")
                    {
                        source = "git";
                    } else {
                        for prefix in ["file:", "link:", "portal:"] {
                            if let Some(path) = specification.strip_prefix(prefix) {
                                source = "path";
                                if let Some(target) =
                                    resolve_relative_manifest_path(relative, path, "package.json")
                                {
                                    self.local_paths.push((
                                        relative.to_string(),
                                        target,
                                        name.clone(),
                                    ));
                                }
                            }
                        }
                    }
                }
                self.push_dependency("npm", name, requirement, kind, relative, source);
            }
        }
        Ok(())
    }

    fn parse_pnpm_workspace(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        let patterns = parse_pnpm_workspace_patterns(&text, relative)?;
        facts.parsed = true;
        let base = workspace_manifest_base(relative);
        for package in patterns {
            let (excluded, pattern) = package
                .strip_prefix('!')
                .map_or((false, package.as_str()), |pattern| (true, pattern));
            self.push_workspace_pattern(relative, &base, pattern, excluded);
        }
        Ok(())
    }

    fn parse_cargo_manifest(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        let manifest: toml::Value = toml::from_str(&text)
            .map_err(|error| ProjectError::Scan(format!("invalid Cargo manifest: {error}")))?;
        facts.parsed = true;
        if let Some(package) = manifest.get("package") {
            facts.package = package
                .get("name")
                .and_then(toml::Value::as_str)
                .map(str::to_string);
            facts.version = package
                .get("version")
                .and_then(toml::Value::as_str)
                .map(str::to_string);
            if let Some(name) = &facts.package {
                self.package_names
                    .entry(name.clone())
                    .or_default()
                    .insert(relative.to_string());
            }
        }
        if let Some(workspace) = manifest.get("workspace") {
            facts.workspace = true;
            let base = workspace_manifest_base(relative);
            for (field, excluded) in [("members", false), ("exclude", true)] {
                if let Some(paths) = workspace.get(field).and_then(toml::Value::as_array) {
                    for path in paths.iter().filter_map(toml::Value::as_str) {
                        self.push_workspace_pattern(relative, &base, path, excluded);
                    }
                }
            }
        }
        collect_cargo_local_dependency_paths(&manifest, relative, &mut self.local_paths);
        for (scope, scope_kind) in [
            (&manifest, "root"),
            (
                manifest
                    .get("workspace")
                    .unwrap_or(&toml::Value::String(String::new())),
                "workspace",
            ),
        ] {
            if scope_kind == "workspace" && !scope.is_table() {
                continue;
            }
            for (section, kind) in [
                ("dependencies", "runtime"),
                ("dev-dependencies", "dev"),
                ("build-dependencies", "build"),
            ] {
                self.collect_cargo_dependencies(scope, section, kind, relative);
            }
        }
        if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
            for target in targets.values() {
                for (section, kind) in [
                    ("dependencies", "runtime"),
                    ("dev-dependencies", "dev"),
                    ("build-dependencies", "build"),
                ] {
                    self.collect_cargo_dependencies(target, section, kind, relative);
                }
            }
        }
        Ok(())
    }

    fn collect_cargo_dependencies(
        &mut self,
        scope: &toml::Value,
        section: &str,
        kind: &str,
        manifest: &str,
    ) {
        let Some(entries) = scope.get(section).and_then(toml::Value::as_table) else {
            return;
        };
        for (alias, specification) in entries {
            let name = specification
                .get("package")
                .and_then(toml::Value::as_str)
                .unwrap_or(alias);
            let requirement = specification
                .get("version")
                .and_then(toml::Value::as_str)
                .map(str::to_string);
            let source = if specification.get("path").is_some() {
                "path"
            } else if specification
                .get("workspace")
                .and_then(toml::Value::as_bool)
                == Some(true)
            {
                "workspace"
            } else if specification.get("git").is_some() {
                "git"
            } else {
                "registry"
            };
            self.push_dependency("cargo", name, requirement, kind, manifest, source);
        }
    }

    fn parse_pyproject(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        let manifest: toml::Value = toml::from_str(&text).map_err(|error| {
            ProjectError::Scan(format!("invalid Python project manifest: {error}"))
        })?;
        facts.parsed = true;
        if let Some(project) = manifest.get("project") {
            facts.package = project
                .get("name")
                .and_then(toml::Value::as_str)
                .map(str::to_string);
            facts.version = project
                .get("version")
                .and_then(toml::Value::as_str)
                .map(str::to_string);
            if let Some(requirements) = project.get("dependencies").and_then(toml::Value::as_array)
            {
                for requirement in requirements.iter().filter_map(toml::Value::as_str) {
                    self.push_python_requirement(requirement, "runtime", relative);
                }
            }
            if let Some(optional) = project
                .get("optional-dependencies")
                .and_then(toml::Value::as_table)
            {
                for requirements in optional.values().filter_map(toml::Value::as_array) {
                    for requirement in requirements.iter().filter_map(toml::Value::as_str) {
                        self.push_python_requirement(requirement, "optional", relative);
                    }
                }
            }
        }
        if let Some(poetry) = manifest.get("tool").and_then(|tool| tool.get("poetry")) {
            facts.package = facts.package.take().or_else(|| {
                poetry
                    .get("name")
                    .and_then(toml::Value::as_str)
                    .map(str::to_string)
            });
            facts.version = facts.version.take().or_else(|| {
                poetry
                    .get("version")
                    .and_then(toml::Value::as_str)
                    .map(str::to_string)
            });
            if let Some(dependencies) = poetry.get("dependencies").and_then(toml::Value::as_table) {
                for (alias, specification) in dependencies {
                    if alias == "python" {
                        continue;
                    }
                    let name = specification
                        .get("package")
                        .and_then(toml::Value::as_str)
                        .unwrap_or(alias);
                    let requirement = specification
                        .get("version")
                        .and_then(toml::Value::as_str)
                        .map(str::to_string);
                    let source = if specification.get("path").is_some() {
                        "path"
                    } else if specification.get("git").is_some() {
                        "git"
                    } else {
                        "registry"
                    };
                    self.push_dependency("python", name, requirement, "runtime", relative, source);
                }
            }
        }
        if let Some(members) = manifest
            .get("tool")
            .and_then(|tool| tool.get("uv"))
            .and_then(|uv| uv.get("workspace"))
            .and_then(|workspace| workspace.get("members"))
            .and_then(toml::Value::as_array)
        {
            let base = workspace_manifest_base(relative);
            for member in members.iter().filter_map(toml::Value::as_str) {
                self.push_workspace_pattern(relative, &base, member, false);
            }
        }
        collect_python_project_local_dependency_paths(&manifest, relative, &mut self.local_paths);
        Ok(())
    }

    fn push_python_requirement(&mut self, requirement: &str, kind: &str, manifest: &str) {
        if let Ok(Some(dependency)) = python_requirement(requirement) {
            let source = if dependency.source.is_empty() {
                "registry".to_string()
            } else {
                dependency.source
            };
            self.push_dependency(
                "python",
                &dependency.name,
                dependency.requirement,
                kind,
                manifest,
                &source,
            );
        }
    }

    fn parse_requirements(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        facts.parsed = true;
        for line in text.lines() {
            self.push_python_requirement(line, "runtime", relative);
        }
        Ok(())
    }

    fn parse_go_manifest(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        let go = parse_go_mod(&text, relative)?;
        facts.parsed = true;
        facts.package = Some(go.module.clone());
        self.package_names
            .entry(go.module.clone())
            .or_default()
            .insert(relative.to_string());
        for (module, version, indirect) in &go.requires {
            self.push_dependency(
                "go",
                module,
                Some(version.clone()),
                if *indirect { "indirect" } else { "runtime" },
                relative,
                "registry",
            );
        }
        Ok(())
    }

    fn parse_go_workspace(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        let uses = parse_go_work(&text, relative)?;
        facts.parsed = true;
        facts.workspace = true;
        for directory in uses {
            let directory = directory
                .trim_end_matches('/')
                .trim_start_matches("./")
                .to_string();
            let target = if directory.is_empty() || directory == "." {
                "go.mod".to_string()
            } else {
                format!("{directory}/go.mod")
            };
            self.local_paths
                .push((relative.to_string(), target, "go.work-use".to_string()));
        }
        Ok(())
    }

    fn parse_maven_manifest(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        let pom = parse_maven_pom(&text, relative)?;
        facts.parsed = true;
        facts.package = pom.coordinate.artifact.clone();
        facts.version = pom.coordinate.version.clone();
        if let Some(artifact) = &facts.package {
            self.package_names
                .entry(artifact.clone())
                .or_default()
                .insert(relative.to_string());
        }
        for module in &pom.modules {
            if let Some(target) = resolve_relative_manifest_path(relative, module, "pom.xml") {
                self.local_paths
                    .push((relative.to_string(), target, "maven-module".to_string()));
            }
        }
        for dependency in &pom.dependencies {
            let Some(artifact) = &dependency.artifact else {
                continue;
            };
            self.push_dependency(
                "maven",
                artifact,
                dependency.version.clone(),
                dependency.scope.as_deref().unwrap_or("runtime"),
                relative,
                "registry",
            );
        }
        Ok(())
    }

    fn parse_gradle_manifest(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        let gradle = parse_gradle(&text, relative)?;
        facts.parsed = true;
        facts.package = gradle.name.clone();
        let base = workspace_manifest_base(relative);
        for module in &gradle.included_modules {
            let module = module.trim_matches('/');
            let target = if module.is_empty() {
                "build.gradle".to_string()
            } else {
                format!("{module}/build.gradle")
            };
            let target = if base.is_empty() {
                target
            } else {
                format!("{base}/{target}")
            };
            self.local_paths
                .push((relative.to_string(), target, "gradle-include".to_string()));
        }
        for (configuration, notation, project_path) in &gradle.dependencies {
            if project_path.is_some() {
                continue;
            }
            let Some(artifact) = notation.split(':').nth(1) else {
                continue;
            };
            self.push_dependency(
                "maven",
                artifact,
                notation.split(':').nth(2).map(str::to_string),
                configuration,
                relative,
                "registry",
            );
        }
        Ok(())
    }

    fn parse_swift_manifest(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        let package = parse_swift_package(&text, relative)?;
        facts.parsed = true;
        facts.package = package.name.clone();
        for (name, source, _, requirement) in &package.dependencies {
            self.push_dependency(
                "swift",
                name,
                requirement.clone(),
                "runtime",
                relative,
                if source.starts_with("url") {
                    "registry"
                } else {
                    "path"
                },
            );
        }
        Ok(())
    }

    fn parse_cmake_manifest(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        let commands = crate::cmake_commands(&text, relative)?;
        facts.parsed = true;
        for (command, arguments) in commands {
            match command.as_str() {
                "project" => {
                    if let Some(name) = arguments.first() {
                        facts.package = Some(name.clone());
                    }
                }
                "add_subdirectory" => {
                    if let Some(directory) = arguments.first() {
                        let base = workspace_manifest_base(relative);
                        let target = if base.is_empty() {
                            format!("{directory}/CMakeLists.txt")
                        } else {
                            format!("{base}/{directory}/CMakeLists.txt")
                        };
                        self.local_paths.push((
                            relative.to_string(),
                            normalize_relative_reference(&target).unwrap_or(target),
                            "cmake-subdirectory".to_string(),
                        ));
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn parse_pubspec_manifest(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        let pubspec = parse_pubspec(&text, relative)?;
        facts.parsed = true;
        facts.package = pubspec.name.clone();
        facts.version = pubspec.version.clone();
        for dependency in &pubspec.dependencies {
            self.push_dependency(
                "dart",
                &dependency.name,
                dependency.requirement.clone(),
                &dependency.dependency_kind,
                relative,
                &dependency.source,
            );
        }
        Ok(())
    }

    fn parse_dotnet_manifest(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        let project = crate::parse_dotnet_project(&text, relative)?;
        facts.parsed = true;
        facts.package = project.assembly_name.clone();
        for (package, version) in &project.packages {
            self.push_dependency(
                "nuget",
                package,
                version.clone(),
                "runtime",
                relative,
                "registry",
            );
        }
        for reference in &project.project_references {
            if let Some(target) = normalize_relative_reference_from(relative, reference) {
                self.local_paths.push((
                    relative.to_string(),
                    target,
                    "project-reference".to_string(),
                ));
            }
        }
        Ok(())
    }

    fn parse_solution_manifest(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        let projects = parse_solution(&text, relative)?;
        facts.parsed = true;
        for (_, project) in projects {
            if let Some(target) = normalize_relative_reference_from(relative, &project) {
                self.local_paths.push((
                    relative.to_string(),
                    target,
                    "solution-project".to_string(),
                ));
            }
        }
        Ok(())
    }

    fn parse_composer_manifest(
        &mut self,
        relative: &str,
        raw: &RawFile,
        facts: &mut ManifestFacts,
    ) -> Result<(), ProjectError> {
        let Some(text) = self.read_manifest_text(relative, raw) else {
            return Ok(());
        };
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|error| ProjectError::Scan(format!("invalid composer manifest: {error}")))?;
        facts.parsed = true;
        facts.package = value
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        for (section, kind) in [("require", "runtime"), ("require-dev", "dev")] {
            let Some(entries) = value.get(section).and_then(serde_json::Value::as_object) else {
                continue;
            };
            for (name, specification) in entries {
                if name == "php" {
                    continue;
                }
                self.push_dependency(
                    "composer",
                    name,
                    specification.as_str().map(str::to_string),
                    kind,
                    relative,
                    "registry",
                );
            }
        }
        Ok(())
    }

    fn push_workspace_pattern(&mut self, source: &str, base: &str, pattern: &str, excluded: bool) {
        match workspace_pattern(source, base, pattern, excluded) {
            Ok(pattern) => self.workspace_patterns.push(pattern),
            Err(error) => self.report(
                Severity::Error,
                "invalid-workspace-pattern",
                error.to_string(),
            ),
        }
    }

    fn push_dependency(
        &mut self,
        ecosystem: &str,
        name: &str,
        requirement: Option<String>,
        kind: &str,
        manifest: &str,
        source: &str,
    ) {
        if self.dependencies.len() >= MAX_INVENTORY_DEPENDENCIES {
            self.report(
                Severity::Warning,
                "dependency-limit",
                format!(
                    "dependency records exceed the {MAX_INVENTORY_DEPENDENCIES}-entry limit; further records were dropped"
                ),
            );
            return;
        }
        let id = format!("dependency:{ecosystem}:{kind}:{name}:{manifest}");
        let record = ProjectDependencyRecord {
            id: id.clone(),
            ecosystem: ecosystem.to_string(),
            name: name.to_string(),
            requirement,
            kind: kind.to_string(),
            source: source.to_string(),
            manifest: manifest.to_string(),
            component_id: None,
            resolved_version: None,
        };
        match self.dependencies.get_mut(&id) {
            Some(existing) => {
                if existing.requirement.is_none() {
                    existing.requirement = record.requirement;
                }
            }
            None => {
                self.dependencies.insert(id, record);
            }
        }
    }

    // -- components --------------------------------------------------------

    fn build_components(&mut self) -> Result<(), ProjectError> {
        let mut roots = BTreeSet::new();
        roots.insert(String::new());
        for facts in &self.manifests {
            if facts.component {
                roots.insert(directory_of(&facts.path));
            }
        }
        let candidates = self
            .manifests
            .iter()
            .filter(|facts| facts.component)
            .map(|facts| facts.path.clone())
            .collect::<BTreeSet<_>>();
        let workspace_members = if self.workspace_patterns.is_empty() {
            Vec::new()
        } else {
            match resolve_workspace_members(&candidates, &self.workspace_patterns) {
                Ok(members) => members,
                Err(error) => {
                    self.report(
                        Severity::Error,
                        "workspace-resolution-failed",
                        error.to_string(),
                    );
                    Vec::new()
                }
            }
        };
        let workspace_member_manifests = workspace_members.into_iter().collect::<BTreeSet<_>>();

        let ordered_roots = roots.into_iter().collect::<Vec<_>>();
        let mut components = Vec::new();
        for root in &ordered_roots {
            let parent = ordered_roots
                .iter()
                .filter(|candidate| candidate.as_str() != root.as_str())
                .filter(|candidate| is_within(candidate, root))
                .max_by_key(|candidate| candidate.len())
                .cloned();
            let evidence = self
                .manifests
                .iter()
                .filter(|facts| directory_of(&facts.path) == *root)
                .map(|facts| ManifestEvidence {
                    manifest: facts.path.clone(),
                    ecosystem: facts.ecosystem.clone(),
                    kind: facts.kind.clone(),
                    package: facts.package.clone(),
                    version: facts.version.clone(),
                    workspace: facts.workspace,
                    parsed: facts.parsed,
                    confidence: if facts.parsed { 95 } else { 55 },
                })
                .collect::<Vec<_>>();
            let name = evidence
                .iter()
                .filter_map(|evidence| evidence.package.clone())
                .next()
                .unwrap_or_else(|| {
                    if root.is_empty() {
                        self.project_name()
                    } else {
                        root.rsplit('/').next().unwrap_or(root).to_string()
                    }
                });
            let kind = if root.is_empty() {
                "repository".to_string()
            } else if evidence.iter().any(|evidence| evidence.workspace) {
                "workspace".to_string()
            } else {
                component_ecosystem(&evidence).to_string()
            };
            let workspace_member = workspace_member_manifests
                .iter()
                .any(|manifest| directory_of(manifest) == *root);
            components.push(SourceComponent {
                id: component_id(root),
                name,
                kind,
                root: root.clone(),
                parent_id: parent.as_deref().map(component_id),
                workspace_member,
                language_groups: Vec::new(),
                manifest_evidence: evidence,
                dependencies: Vec::new(),
            });
        }
        self.components = components;
        Ok(())
    }

    fn project_name(&self) -> String {
        self.root
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "project".to_string())
    }

    fn assign_components(&mut self) {
        let components = self
            .components
            .iter()
            .map(|component| (component.root.clone(), component.id.clone()))
            .collect::<BTreeMap<_, _>>();
        for file in &mut self.files {
            file.component_id = Some(component_for(&components, &file.relative_path));
        }
        for dependency in self.dependencies.values_mut() {
            dependency.component_id = Some(component_for(&components, &dependency.manifest));
        }
        let mut edges = BTreeMap::<(String, String, String), String>::new();
        for (source, target, dependency) in &self.local_paths {
            let from = component_for(&components, source);
            let to = component_for(&components, target);
            if from == to {
                continue;
            }
            edges
                .entry((from, to, dependency.clone()))
                .or_insert_with(|| "local".to_string());
        }
        for (source_manifest, dependency) in &self.workspace_package_dependencies {
            let from = component_for(&components, source_manifest);
            let Some(targets) = self.package_names.get(dependency) else {
                continue;
            };
            if targets.len() != 1 {
                continue;
            }
            let to = component_for(&components, targets.first().expect("one target"));
            if from == to {
                continue;
            }
            edges
                .entry((from, to, dependency.clone()))
                .or_insert_with(|| "workspace".to_string());
        }
        let mut component_edges = BTreeMap::<String, Vec<ComponentDependencyEdge>>::new();
        for ((from, to, dependency), kind) in edges {
            component_edges
                .entry(from.clone())
                .or_default()
                .push(ComponentDependencyEdge {
                    from,
                    to,
                    dependency,
                    kind,
                });
        }
        for component in &mut self.components {
            component.dependencies = component_edges.remove(&component.id).unwrap_or_default();
        }
    }

    // -- language groups ---------------------------------------------------

    fn build_language_groups(&mut self) {
        let component_manifests = self
            .components
            .iter()
            .map(|component| (component.root.clone(), component.manifest_evidence.clone()))
            .collect::<BTreeMap<_, _>>();
        let mut groups = BTreeMap::<(String, String), LanguageGroup>::new();
        for file in &self.files {
            let (Some(language), Some(component)) = (&file.language, &file.component_id) else {
                continue;
            };
            if !matches!(
                file.kind,
                SourceFileKind::SupportedSource
                    | SourceFileKind::IdentifiedOnlySource
                    | SourceFileKind::TestFixture
            ) {
                continue;
            }
            if !frontend_accepts(language, &file.relative_path) {
                continue;
            }
            let group = groups
                .entry((component.clone(), language.clone()))
                .or_insert_with(|| LanguageGroup {
                    id: group_id(
                        component.strip_prefix("component:").unwrap_or(component),
                        language,
                    ),
                    language: language.clone(),
                    semantic_profile: semantic_profile(language).to_string(),
                    files: Vec::new(),
                    component_ids: vec![component.clone()],
                    frontend_status: frontend_status(language).to_string(),
                    manifest_roots: Vec::new(),
                });
            group.files.push(file.id.clone());
        }
        let mut roots_filled = BTreeSet::new();
        for ((component_root, language), group) in &mut groups {
            if roots_filled.insert((component_root.clone(), language.clone())) {
                let manifests = component_manifests
                    .get(component_root)
                    .map(|evidence| {
                        evidence
                            .iter()
                            .filter(|evidence| {
                                manifest_language(evidence.ecosystem.as_str())
                                    == Some(language.as_str())
                            })
                            .map(|evidence| evidence.manifest.clone())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                group.manifest_roots = manifests;
            }
            group.files.sort();
            group.files.dedup();
        }
        self.language_groups = groups.into_values().collect();
        let mut file_groups = BTreeMap::<String, String>::new();
        for group in &self.language_groups {
            for file in &group.files {
                file_groups.insert(file.clone(), group.id.clone());
            }
        }
        let mut component_groups = BTreeMap::<String, Vec<String>>::new();
        for group in &self.language_groups {
            for component in &group.component_ids {
                component_groups
                    .entry(component.clone())
                    .or_default()
                    .push(group.id.clone());
            }
        }
        for file in &mut self.files {
            file.group_id = file_groups.get(&file.id).cloned();
            file.translatable = file.group_id.is_some()
                && frontend_status(file.language.as_deref().unwrap_or("")) == STATUS_SEMANTIC
                && matches!(
                    file.kind,
                    SourceFileKind::SupportedSource | SourceFileKind::TestFixture
                );
        }
        for component in &mut self.components {
            component.language_groups = component_groups.remove(&component.id).unwrap_or_default();
            component.language_groups.sort();
        }
    }

    // -- finalize ----------------------------------------------------------

    fn finalize(mut self) -> Result<ProjectSourceInventory, ProjectError> {
        let project_root = ProjectRoot {
            path: self.root.to_string_lossy().replace('\\', "/"),
            name: self.project_name(),
        };
        let mut project_graph = ProjectGraph {
            component_ids: self
                .components
                .iter()
                .map(|component| component.id.clone())
                .collect(),
            edges: Vec::new(),
        };
        for component in &self.components {
            if let Some(parent) = &component.parent_id {
                project_graph.edges.push(ProjectGraphEdge {
                    from: parent.clone(),
                    to: component.id.clone(),
                    kind: "contains".to_string(),
                    label: None,
                });
            }
            for dependency in &component.dependencies {
                project_graph.edges.push(ProjectGraphEdge {
                    from: dependency.from.clone(),
                    to: dependency.to.clone(),
                    kind: "depends-on".to_string(),
                    label: Some(dependency.dependency.clone()),
                });
            }
        }
        project_graph.edges.sort_by(|left, right| {
            (&left.from, &left.to, &left.kind, &left.label).cmp(&(
                &right.from,
                &right.to,
                &right.kind,
                &right.label,
            ))
        });
        project_graph.edges.dedup();
        self.contracts
            .sort_by(|left, right| left.path.cmp(&right.path));
        self.contracts.dedup();
        let dependencies = self.dependencies.into_values().collect::<Vec<_>>();
        if self.suppressed_diagnostics > 0 {
            self.diagnostics.push(Diagnostic {
                code: "diagnostics-truncated".to_string(),
                severity: Severity::Warning,
                stage: "project-inventory".to_string(),
                message: format!(
                    "{} additional diagnostics were suppressed at the {MAX_INVENTORY_DIAGNOSTICS}-diagnostic limit",
                    self.suppressed_diagnostics
                ),
                remediation: None,
            });
        }
        let fingerprint = compute_fingerprint(
            &self.files,
            &self.components,
            &self.language_groups,
            &dependencies,
            &self.contracts,
        );
        Ok(ProjectSourceInventory {
            schema_version: PROJECT_SOURCE_INVENTORY_SCHEMA_VERSION,
            project_root,
            components: self.components,
            language_groups: self.language_groups,
            files: self.files,
            project_graph,
            dependencies,
            contracts: self.contracts,
            diagnostics: self.diagnostics,
            fingerprint,
        })
    }
}

// ---------------------------------------------------------------------------
// Path classification
// ---------------------------------------------------------------------------

fn file_id(relative: &str) -> String {
    format!("file:{relative}")
}

fn component_id(root: &str) -> String {
    if root.is_empty() {
        "component:.".to_string()
    } else {
        format!("component:{root}")
    }
}

fn group_id(component_root: &str, language: &str) -> String {
    let root = if component_root.is_empty() {
        "."
    } else {
        component_root
    };
    format!("group:{root}:{language}")
}

fn directory_of(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((directory, _)) => directory.to_string(),
        None => String::new(),
    }
}

fn file_name_lower(relative: &str) -> String {
    relative
        .rsplit('/')
        .next()
        .unwrap_or(relative)
        .to_ascii_lowercase()
}

fn is_within(root: &str, path: &str) -> bool {
    if root.is_empty() {
        return true;
    }
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Deepest component containing `path`.
fn component_for(components: &BTreeMap<String, String>, path: &str) -> String {
    let mut directory = directory_of(path);
    loop {
        if let Some(component) = components.get(&directory) {
            return component.clone();
        }
        if directory.is_empty() {
            break;
        }
        directory = directory_of(&directory);
    }
    components
        .get("")
        .cloned()
        .unwrap_or_else(|| "component:.".to_string())
}

fn component_ecosystem(evidence: &[ManifestEvidence]) -> &'static str {
    const PRIORITY: &[&str] = &[
        "npm", "cargo", "python", "go", "maven", "gradle", "dotnet", "swift", "cmake", "meson",
        "dart", "composer", "ruby", "elixir", "scala", "ocaml",
    ];
    for ecosystem in PRIORITY {
        if evidence
            .iter()
            .any(|evidence| evidence.ecosystem == *ecosystem)
        {
            return ecosystem;
        }
    }
    "manifest"
}

fn manifest_language(ecosystem: &str) -> Option<&'static str> {
    let language = match ecosystem {
        "npm" | "pnpm" => "typescript",
        "python" => "python",
        "go" => "go",
        "maven" | "gradle" => "java",
        "cargo" => "rust",
        "dotnet" => "csharp",
        "swift" => "swift",
        "dart" => "dart",
        "composer" => "php",
        "ruby" => "ruby",
        _ => return None,
    };
    Some(language)
}

fn ev(path: &str, kind: &str, value: impl Into<String>, confidence: u8) -> Evidence {
    Evidence {
        kind: kind.to_string(),
        value: value.into(),
        path: path.to_string(),
        confidence,
    }
}

fn classified(
    kind: SourceFileKind,
    language: Option<String>,
    evidence: Vec<Evidence>,
) -> PathClassification {
    PathClassification {
        kind,
        language,
        evidence,
        contract: None,
    }
}

/// Classify one path without reading its content.
fn classify_path(relative: &str, options: &InventoryOptions) -> PathClassification {
    let mut segments = relative.split('/').collect::<Vec<_>>();
    let name = segments.pop().unwrap_or(relative);
    let lower = name.to_ascii_lowercase();
    let directories = segments;

    if is_secret_name(&lower)
        || directories
            .iter()
            .any(|directory| is_secret_directory(directory))
    {
        return classified(
            SourceFileKind::Secret,
            None,
            vec![ev(relative, "path", "secret-or-sensitive", 90)],
        );
    }
    if is_junk_name(&lower) {
        return classified(
            SourceFileKind::Ignored,
            None,
            vec![ev(relative, "filename", "editor-or-os-junk", 95)],
        );
    }
    if let Some(directory) = directories
        .iter()
        .find(|directory| is_vendored_directory(directory))
    {
        let (language, mut evidence) = detected_language(relative, name, options);
        evidence.insert(
            0,
            ev(
                relative,
                "path",
                format!("vendored-directory:{directory}"),
                95,
            ),
        );
        return classified(SourceFileKind::Vendored, language, evidence);
    }
    if let Some(directory) = directories
        .iter()
        .find(|directory| is_generated_directory(directory))
    {
        let (language, mut evidence) = detected_language(relative, name, options);
        evidence.insert(
            0,
            ev(
                relative,
                "path",
                format!("generated-directory:{directory}"),
                90,
            ),
        );
        return classified(SourceFileKind::Generated, language, evidence);
    }
    if let Some(reason) = generated_name_reason(&lower) {
        let (language, mut evidence) = detected_language(relative, name, options);
        evidence.insert(
            0,
            ev(relative, "filename", format!("generated:{reason}"), 90),
        );
        return classified(SourceFileKind::Generated, language, evidence);
    }
    if directories
        .iter()
        .any(|directory| is_test_directory(directory))
        || is_test_name(&lower)
    {
        let (language, mut evidence) = detected_language(relative, name, options);
        evidence.insert(0, ev(relative, "path", "test-or-fixture", 85));
        return classified(SourceFileKind::TestFixture, language, evidence);
    }
    if let Some(descriptor) = manifest_descriptor(&lower) {
        let evidence = vec![ev(relative, "filename", lower.clone(), 100)];
        if descriptor.lockfile {
            return classified(SourceFileKind::Lockfile, None, evidence);
        }
        return classified(SourceFileKind::Manifest, None, evidence);
    }
    if let Some(contract) = contract_kind(&lower) {
        return PathClassification {
            kind: SourceFileKind::Configuration,
            language: None,
            evidence: vec![
                ev(relative, "filename", lower.clone(), 85),
                ev(relative, "contract", contract, 80),
            ],
            contract: Some(contract),
        };
    }
    if is_configuration_name(&lower) {
        return classified(
            SourceFileKind::Configuration,
            None,
            vec![ev(relative, "filename", lower.clone(), 85)],
        );
    }
    if is_documentation_name(&lower) {
        return classified(
            SourceFileKind::Documentation,
            None,
            vec![ev(relative, "extension", lower.clone(), 80)],
        );
    }
    if is_asset_name(&lower) {
        return classified(
            SourceFileKind::Asset,
            None,
            vec![ev(relative, "extension", lower.clone(), 75)],
        );
    }

    let (language, evidence) = detected_language(relative, name, options);
    if let Some(language) = language {
        let supported =
            frontend_status(&language) == STATUS_SEMANTIC && frontend_accepts(&language, relative);
        let kind = if supported {
            SourceFileKind::SupportedSource
        } else {
            SourceFileKind::IdentifiedOnlySource
        };
        return classified(kind, Some(language), evidence);
    }
    classified(
        SourceFileKind::Unknown,
        None,
        vec![ev(relative, "path", "no-classification-rule", 20)],
    )
}

fn detected_language(
    relative: &str,
    name: &str,
    options: &InventoryOptions,
) -> (Option<String>, Vec<Evidence>) {
    let Some(extension) = Path::new(name).extension().and_then(|value| value.to_str()) else {
        return (None, Vec::new());
    };
    let lower = extension.to_ascii_lowercase();
    if let Some(overridden) = options.extension_overrides.get(&lower) {
        return (
            Some(overridden.clone()),
            vec![ev(
                relative,
                "override",
                format!("{lower}->{overridden}"),
                90,
            )],
        );
    }
    let Some(language) = language_for_extension(&lower) else {
        return (None, Vec::new());
    };
    let mut evidence = vec![ev(relative, "extension", lower.clone(), 65)];
    if extension != lower {
        evidence.push(ev(
            relative,
            "case",
            "extension differs only by case from the canonical spelling",
            40,
        ));
    }
    (Some(language.to_string()), evidence)
}

fn is_secret_directory(name: &str) -> bool {
    matches!(name, "secrets" | ".ssh" | ".gnupg")
}

fn is_secret_name(lower: &str) -> bool {
    if lower == ".env" || lower.starts_with(".env.") {
        return !matches!(
            lower,
            ".env.example" | ".env.sample" | ".env.template" | ".env.dist"
        );
    }
    matches!(
        lower,
        "id_rsa"
            | "id_dsa"
            | "id_ecdsa"
            | "id_ed25519"
            | "credentials"
            | "credentials.json"
            | ".netrc"
            | ".pgpass"
    ) || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.ends_with(".jks")
        || lower.ends_with(".keystore")
        || lower.starts_with("secrets.")
}

fn is_junk_name(lower: &str) -> bool {
    matches!(
        lower,
        ".ds_store" | "thumbs.db" | "desktop.ini" | ".gitkeep"
    ) || lower.ends_with('~')
        || lower.ends_with(".swp")
        || lower.ends_with(".swo")
        || lower.ends_with(".tmp")
        || lower.ends_with(".bak")
        || lower.ends_with(".orig")
}

fn is_vendored_directory(name: &str) -> bool {
    matches!(
        name,
        "vendor" | "vendored" | "third_party" | "third-party" | "3rdparty" | "external"
    )
}

fn is_generated_directory(name: &str) -> bool {
    matches!(
        name,
        "dist" | "build" | "out" | "coverage" | "gen" | "generated" | "__generated__"
    )
}

fn is_pruned_directory(name: &str) -> bool {
    name.starts_with(".universal-staging-")
        || name.starts_with(".universal-dto-staging-")
        || matches!(
            name,
            ".git"
                | ".hg"
                | ".svn"
                | "node_modules"
                | "target"
                | ".next"
                | ".nuxt"
                | ".turbo"
                | ".gradle"
                | ".idea"
                | "__pycache__"
                | ".venv"
                | "venv"
                | ".tox"
                | ".mypy_cache"
                | ".pytest_cache"
        )
}

fn is_test_directory(name: &str) -> bool {
    matches!(
        name,
        "test"
            | "tests"
            | "spec"
            | "specs"
            | "__tests__"
            | "__mocks__"
            | "testdata"
            | "test_data"
            | "fixtures"
            | "fixture"
            | "e2e"
            | "integration_test"
            | "integration_tests"
            | "androidTest"
    )
}

fn is_test_name(lower: &str) -> bool {
    lower.starts_with("test_")
        || lower.starts_with("conftest.")
        || lower.ends_with("_test.go")
        || lower.ends_with("_test.py")
        || lower.ends_with("_test.rs")
        || lower.ends_with("Test.java")
        || lower.ends_with("Tests.java")
        || lower.ends_with("IT.java")
        || lower.contains(".test.")
        || lower.contains(".spec.")
        || lower.contains("_spec.")
}

fn generated_name_reason(lower: &str) -> Option<&'static str> {
    if lower.ends_with(".d.ts") || lower.ends_with(".d.mts") || lower.ends_with(".d.cts") {
        Some("typescript-declaration")
    } else if lower.ends_with(".min.js")
        || lower.ends_with(".min.mjs")
        || lower.ends_with(".min.css")
    {
        Some("minified")
    } else if lower.ends_with(".bundle.js") || lower.ends_with(".chunk.js") {
        Some("bundled")
    } else if lower.ends_with(".map") {
        Some("source-map")
    } else if lower.ends_with(".pyi") {
        Some("python-stub")
    } else if lower.ends_with("_pb2.py") || lower.ends_with("_pb2_grpc.py") {
        Some("protobuf-python")
    } else if lower.ends_with(".pb.go") || lower.ends_with("_grpc.pb.go") {
        Some("protobuf-go")
    } else if lower.ends_with(".g.dart") || lower.ends_with(".freezed.dart") {
        Some("dart-codegen")
    } else if lower.ends_with(".designer.cs")
        || lower.ends_with(".g.cs")
        || lower.ends_with(".g.i.cs")
    {
        Some("dotnet-codegen")
    } else if lower.contains(".generated.") || lower.contains(".gen.") {
        Some("generated-name")
    } else {
        None
    }
}

fn is_configuration_name(lower: &str) -> bool {
    const EXACT: &[&str] = &[
        "makefile",
        "gnumakefile",
        "dockerfile",
        "jenkinsfile",
        "procfile",
        ".editorconfig",
        ".gitignore",
        ".gitattributes",
        ".gitmodules",
        ".dockerignore",
        ".npmignore",
        ".prettierignore",
        ".eslintignore",
        ".npmrc",
        ".yarnrc",
        ".yarnrc.yml",
        ".python-version",
        ".nvmrc",
        ".node-version",
        ".tool-versions",
        "rust-toolchain.toml",
        "rustfmt.toml",
        ".rustfmt.toml",
        "clippy.toml",
        ".clippy.toml",
        "deny.toml",
        ".pre-commit-config.yaml",
        "angular.json",
        "tsconfig.json",
        "jsconfig.json",
        "cmakepresets.json",
    ];
    if EXACT.contains(&lower) {
        return true;
    }
    if lower.starts_with("tsconfig.") && lower.ends_with(".json") {
        return true;
    }
    if lower.starts_with("docker-compose") || lower.starts_with("compose.") {
        return true;
    }
    const PREFIXES: &[&str] = &[
        ".eslintrc",
        "eslint.config.",
        ".prettierrc",
        "prettier.config.",
        "jest.config.",
        "vitest.config.",
        "vite.config.",
        "webpack.config.",
        "rollup.config.",
        "babel.config.",
        ".babelrc",
        "tailwind.config.",
        "postcss.config.",
        "next.config.",
        "nuxt.config.",
        "svelte.config.",
        "playwright.config.",
        "cypress.config.",
        "karma.conf.",
        "tsup.config.",
        "esbuild.config.",
        "mkdocs.",
    ];
    if PREFIXES.iter().any(|prefix| lower.starts_with(prefix)) {
        return true;
    }
    matches!(
        Path::new(lower)
            .extension()
            .and_then(|value| value.to_str()),
        Some("ini" | "cfg" | "conf" | "properties" | "toml" | "yaml" | "yml" | "json" | "xml")
    )
}

fn is_documentation_name(lower: &str) -> bool {
    matches!(
        Path::new(lower)
            .extension()
            .and_then(|value| value.to_str()),
        Some("md" | "markdown" | "rst" | "adoc" | "asciidoc" | "txt")
    ) || lower.starts_with("readme")
        || lower.starts_with("license")
        || lower.starts_with("changelog")
        || lower.starts_with("contributing")
        || lower.starts_with("authors")
        || lower.starts_with("notice")
}

fn is_asset_name(lower: &str) -> bool {
    matches!(
        Path::new(lower)
            .extension()
            .and_then(|value| value.to_str()),
        Some(
            "png"
                | "jpg"
                | "jpeg"
                | "gif"
                | "svg"
                | "webp"
                | "ico"
                | "bmp"
                | "tif"
                | "tiff"
                | "avif"
                | "woff"
                | "woff2"
                | "ttf"
                | "otf"
                | "eot"
                | "mp3"
                | "wav"
                | "ogg"
                | "flac"
                | "mp4"
                | "webm"
                | "mov"
                | "avi"
                | "mkv"
                | "pdf"
                | "zip"
                | "tar"
                | "gz"
                | "tgz"
                | "bz2"
                | "xz"
                | "7z"
                | "rar"
                | "csv"
                | "tsv"
                | "parquet"
                | "db"
                | "sqlite"
                | "sqlite3"
                | "bin"
                | "dat"
                | "glb"
                | "gltf"
                | "obj"
                | "fbx"
                | "class"
                | "jar"
                | "war"
                | "ear"
                | "o"
                | "a"
                | "so"
                | "dll"
                | "exe"
                | "dylib"
                | "wasm"
        )
    )
}

fn manifest_descriptor(lower: &str) -> Option<ManifestDescriptor> {
    let descriptor = match lower {
        "package.json" => ManifestDescriptor::manifest("npm", "package").component(),
        "package-lock.json" | "npm-shrinkwrap.json" => {
            ManifestDescriptor::lockfile("npm", "lockfile")
        }
        "yarn.lock" => ManifestDescriptor::lockfile("yarn", "lockfile"),
        "pnpm-lock.yaml" => ManifestDescriptor::lockfile("pnpm", "lockfile"),
        "pnpm-workspace.yaml" => ManifestDescriptor::manifest("pnpm", "workspace").workspace(),
        "bun.lock" | "bun.lockb" => ManifestDescriptor::lockfile("bun", "lockfile"),
        "cargo.toml" => ManifestDescriptor::manifest("cargo", "package").component(),
        "cargo.lock" => ManifestDescriptor::lockfile("cargo", "lockfile"),
        "pyproject.toml" => ManifestDescriptor::manifest("python", "project").component(),
        "poetry.lock" => ManifestDescriptor::lockfile("python", "lockfile"),
        "uv.lock" => ManifestDescriptor::lockfile("python", "lockfile"),
        "pipfile" => ManifestDescriptor::manifest("python", "pipfile").component(),
        "pipfile.lock" => ManifestDescriptor::lockfile("python", "lockfile"),
        "setup.py" | "setup.cfg" => ManifestDescriptor::manifest("python", "setup"),
        "go.mod" => ManifestDescriptor::manifest("go", "module").component(),
        "go.work" => ManifestDescriptor::manifest("go", "workspace").workspace(),
        "go.sum" => ManifestDescriptor::lockfile("go", "lockfile"),
        "pom.xml" => ManifestDescriptor::manifest("maven", "project").component(),
        "build.gradle" | "build.gradle.kts" => {
            ManifestDescriptor::manifest("gradle", "build").component()
        }
        "settings.gradle" | "settings.gradle.kts" => {
            ManifestDescriptor::manifest("gradle", "settings").workspace()
        }
        "libs.versions.toml" => ManifestDescriptor::manifest("gradle", "catalog"),
        "package.swift" => ManifestDescriptor::manifest("swift", "package").component(),
        "package.resolved" => ManifestDescriptor::lockfile("swift", "lockfile"),
        "cmakelists.txt" => ManifestDescriptor::manifest("cmake", "project").component(),
        "meson.build" => ManifestDescriptor::manifest("meson", "project").component(),
        "pubspec.yaml" => ManifestDescriptor::manifest("dart", "package").component(),
        "pubspec.lock" => ManifestDescriptor::lockfile("dart", "lockfile"),
        "directory.packages.props" => ManifestDescriptor::manifest("dotnet", "central-packages"),
        "packages.lock.json" => ManifestDescriptor::lockfile("dotnet", "lockfile"),
        "composer.json" => ManifestDescriptor::manifest("composer", "package").component(),
        "gemfile" => ManifestDescriptor::manifest("ruby", "gemfile").component(),
        "gemfile.lock" => ManifestDescriptor::lockfile("ruby", "lockfile"),
        "mix.exs" => ManifestDescriptor::manifest("elixir", "project").component(),
        "build.sbt" => ManifestDescriptor::manifest("scala", "project").component(),
        "dune-project" => ManifestDescriptor::manifest("ocaml", "project").component(),
        "makefile" | "gnumakefile" => ManifestDescriptor::manifest("make", "build"),
        _ => {
            if lower.ends_with(".csproj")
                || lower.ends_with(".fsproj")
                || lower.ends_with(".vbproj")
            {
                ManifestDescriptor::manifest("dotnet", "project").component()
            } else if lower.ends_with(".sln") {
                ManifestDescriptor::manifest("dotnet", "solution").workspace()
            } else if lower.starts_with("requirements")
                && (lower.ends_with(".txt") || lower.ends_with(".in"))
            {
                ManifestDescriptor::manifest("python", "requirements")
            } else if lower == "constraints.txt" {
                ManifestDescriptor::manifest("python", "constraints")
            } else {
                return None;
            }
        }
    };
    Some(descriptor)
}

fn contract_kind(lower: &str) -> Option<&'static str> {
    if matches!(
        lower,
        "openapi.json"
            | "openapi.yaml"
            | "openapi.yml"
            | "swagger.json"
            | "swagger.yaml"
            | "swagger.yml"
    ) {
        Some("openapi")
    } else if lower.starts_with("asyncapi.") {
        Some("asyncapi")
    } else if lower.ends_with(".proto") {
        Some("protobuf")
    } else if lower.ends_with(".graphql") || lower.ends_with(".gql") {
        Some("graphql")
    } else if lower.ends_with(".wsdl") {
        Some("wsdl")
    } else if lower.ends_with(".xsd") {
        Some("xml-schema")
    } else if lower.ends_with(".avsc") {
        Some("avro-schema")
    } else if lower.ends_with(".thrift") {
        Some("thrift")
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Content and fingerprint
// ---------------------------------------------------------------------------

/// Hash one file and detect whether its bytes are valid UTF-8.
///
/// Files above [`MAX_INVENTORY_DIGEST_BYTES`] are not hashed at all; files
/// above [`MAX_INVENTORY_TEXT_BYTES`] are streamed, so memory stays bounded
/// at the text limit.
fn read_digest(path: &Path, size: u64) -> Result<(Option<String>, EncodingStatus), std::io::Error> {
    if size > MAX_INVENTORY_DIGEST_BYTES {
        return Ok((None, EncodingStatus::NotChecked));
    }
    if size <= MAX_INVENTORY_TEXT_BYTES {
        let bytes = fs::read(path)?;
        let encoding = if std::str::from_utf8(&bytes).is_ok() {
            EncodingStatus::Utf8
        } else {
            EncodingStatus::NonUtf8
        };
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        return Ok((Some(hex::encode(hasher.finalize())), encoding));
    }
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok((
        Some(hex::encode(hasher.finalize())),
        EncodingStatus::NotChecked,
    ))
}

fn compute_fingerprint(
    files: &[SourceFileRecord],
    components: &[SourceComponent],
    groups: &[LanguageGroup],
    dependencies: &[ProjectDependencyRecord],
    contracts: &[ExternalContractRecord],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"universal.project.source-inventory\0");
    hasher.update(PROJECT_SOURCE_INVENTORY_SCHEMA_VERSION.to_le_bytes());
    for file in files {
        hasher.update(file.relative_path.as_bytes());
        hasher.update([0]);
        hasher.update(file.kind.id().as_bytes());
        hasher.update([0]);
        hasher.update(file.language.as_deref().unwrap_or("").as_bytes());
        hasher.update([0]);
        hasher.update(file.size_bytes.to_le_bytes());
        match &file.content_digest {
            Some(digest) => {
                hasher.update([1]);
                hasher.update(digest.as_bytes());
            }
            None => hasher.update([0]),
        }
        hasher.update([0]);
    }
    for component in components {
        hasher.update(component.id.as_bytes());
        hasher.update([0]);
        hasher.update(component.kind.as_bytes());
        hasher.update([0]);
        hasher.update([u8::from(component.workspace_member)]);
        for evidence in &component.manifest_evidence {
            hasher.update(evidence.manifest.as_bytes());
            hasher.update([0]);
            hasher.update(evidence.ecosystem.as_bytes());
            hasher.update([0]);
            hasher.update(evidence.package.as_deref().unwrap_or("").as_bytes());
            hasher.update([0]);
        }
        for dependency in &component.dependencies {
            hasher.update(dependency.from.as_bytes());
            hasher.update([0]);
            hasher.update(dependency.to.as_bytes());
            hasher.update([0]);
            hasher.update(dependency.dependency.as_bytes());
            hasher.update([0]);
        }
    }
    for group in groups {
        hasher.update(group.id.as_bytes());
        hasher.update([0]);
        hasher.update(group.frontend_status.as_bytes());
        hasher.update([0]);
    }
    for dependency in dependencies {
        hasher.update(dependency.id.as_bytes());
        hasher.update([0]);
        hasher.update(dependency.source.as_bytes());
        hasher.update([0]);
        hasher.update(dependency.requirement.as_deref().unwrap_or("").as_bytes());
        hasher.update([0]);
    }
    for contract in contracts {
        hasher.update(contract.path.as_bytes());
        hasher.update([0]);
        hasher.update(contract.kind.as_bytes());
        hasher.update([0]);
    }
    hex::encode(hasher.finalize())
}

/// Normalize a project-relative reference (`a/./b/../c`) against a manifest.
fn normalize_relative_reference(reference: &str) -> Option<String> {
    let mut components = Vec::new();
    for component in Path::new(reference).components() {
        match component {
            std::path::Component::Normal(value) => components.push(value.to_str()?.to_string()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                components.pop()?;
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => return None,
        }
    }
    Some(components.join("/"))
}

/// Normalize a reference relative to the directory of `source_manifest`.
fn normalize_relative_reference_from(source_manifest: &str, reference: &str) -> Option<String> {
    let reference = reference.replace('\\', "/");
    let base = directory_of(source_manifest);
    let joined = if base.is_empty() {
        reference
    } else {
        format!("{base}/{reference}")
    };
    normalize_relative_reference(&joined)
}
