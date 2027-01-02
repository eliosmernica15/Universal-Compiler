use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use universal_core::{
    Evidence, ProjectAnalysis, ProjectDependencyEdge, SourceSpan, SyntaxParseFile,
    SyntaxParseReport, Technology, TypeScriptDto, TypeScriptDtoImport, TypeScriptDtoProperty,
    SCHEMA_VERSION,
};
use walkdir::WalkDir;

mod c_semantic;
mod cpp_semantic;
mod csharp_semantic;
mod dart_semantic;
mod frontend_registry;
mod go_semantic;
mod inventory;
mod java_semantic;
mod javascript_jsdoc;
mod kotlin_semantic;
mod objc_semantic;
mod php_semantic;
mod scala_semantic;
mod swift_semantic;
mod vbnet_semantic;
mod zig_semantic;
pub use c_semantic::{extract_c_semantic_ir, read_c_sources};
pub use cpp_semantic::{extract_cpp_semantic_ir, read_cpp_sources};
pub use csharp_semantic::{extract_csharp_semantic_ir, read_csharp_sources};
pub use dart_semantic::{extract_dart_semantic_ir, read_dart_sources};
pub use frontend_registry::{
    assemble_project_ir, descriptor_catalog, frontend_descriptor, frontend_descriptors,
    run_frontends, FrontendDescriptor, FrontendResult, FrontendStatus, MAX_CONCURRENT_FRONTENDS,
};
pub use go_semantic::{extract_go_semantic_ir, read_go_sources};
pub use kotlin_semantic::{extract_kotlin_semantic_ir, read_kotlin_sources};
pub use objc_semantic::{extract_objc_semantic_ir, read_objc_sources};
pub use php_semantic::{extract_php_semantic_ir, read_php_sources};
pub use scala_semantic::{extract_scala_semantic_ir, read_scala_sources};
pub use swift_semantic::{extract_swift_semantic_ir, read_swift_sources};
pub use vbnet_semantic::{extract_vbnet_semantic_ir, read_vbnet_sources};
pub use zig_semantic::{extract_zig_semantic_ir, read_zig_sources};
mod rust_semantic;
pub use inventory::{
    canonical_language_id, frontend_status, read_module_sources_for_selection,
    read_project_inventory, read_project_inventory_with_options, EncodingStatus,
    ExternalContractRecord, InventoryOptions, LanguageGroup, ManifestEvidence,
    ProjectDependencyRecord, ProjectGraph, ProjectGraphEdge, ProjectRoot, ProjectSourceInventory,
    SelectionRequest, SelectionResolution, SourceComponent, SourceFileKind, SourceFileRecord,
    SourceSelection, KNOWN_LANGUAGE_IDS, MAX_INVENTORY_DIGEST_BYTES, MAX_INVENTORY_ENTRIES,
    PROJECT_SOURCE_INVENTORY_SCHEMA_VERSION, SUPPORTED_SOURCE_LANGUAGES,
};
pub use java_semantic::{extract_java_semantic_ir, read_java_sources};
pub use rust_semantic::{extract_rust_semantic_ir, read_rust_sources};
mod typescript_semantic;
pub use typescript_semantic::{extract_typescript_semantic_ir, read_typescript_sources};

mod python_semantic;
pub use python_semantic::{extract_python_semantic_ir, read_python_sources};

/// Read all project files as bounded source contents for an external frontend.
///
/// Paths are project-relative and content is capped per file; symlinks and
/// ignored build/dependency directories are skipped.
pub fn read_project_sources(path: &Path) -> Result<Vec<(String, Vec<u8>)>, ProjectError> {
    let root = canonicalize_root(path)?;
    let walker = WalkDir::new(&root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || !entry.file_type().is_dir()
                || !entry.file_name().to_str().is_some_and(is_ignored_component)
        });
    let mut sources = Vec::new();
    for (entries, entry) in walker.enumerate() {
        if entries >= MAX_DIRECTORY_ENTRIES {
            return Err(ProjectError::Scan(format!(
                "source scan exceeds the {MAX_DIRECTORY_ENTRIES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let metadata = entry
            .metadata()
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        if metadata.len() > MAX_PACKAGE_MANIFEST_BYTES {
            return Err(ProjectError::Scan(format!(
                "source file exceeds the {MAX_PACKAGE_MANIFEST_BYTES}-byte limit: {}",
                entry.path().display()
            )));
        }
        let relative = entry
            .path()
            .strip_prefix(&root)
            .unwrap_or(entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        sources.push((relative, std::fs::read(entry.path())?));
    }
    sources.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(sources)
}

/// List project-relative file paths without reading their contents. Ignored
/// build/dependency directories and symlinks are skipped, and the walk is
/// bounded by the same entry limit as the other scanners.
pub fn list_project_files(path: &Path) -> Result<Vec<String>, ProjectError> {
    let root = canonicalize_root(path)?;
    let mut files = Vec::new();
    let mut entries = 0usize;
    let walker = WalkDir::new(&root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || !entry.file_type().is_dir()
                || !entry.file_name().to_str().is_some_and(is_ignored_component)
        });
    for entry in walker {
        entries += 1;
        if entries > MAX_DIRECTORY_ENTRIES {
            return Err(ProjectError::Scan(format!(
                "source scan exceeds the {MAX_DIRECTORY_ENTRIES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        files.push(
            entry
                .path()
                .strip_prefix(&root)
                .unwrap_or(entry.path())
                .to_string_lossy()
                .replace('\\', "/"),
        );
    }
    files.sort();
    Ok(files)
}

/// Source language detected from the files present in a project directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceLanguage {
    TypeScript,
    Python,
    Go,
    Java,
    Rust,
    C,
    Cpp,
    CSharp,
    Kotlin,
    Dart,
    Swift,
    Scala,
    Zig,
    Php,
    VBNet,
    ObjectiveC,
}

impl SourceLanguage {
    pub fn id(self) -> &'static str {
        match self {
            Self::TypeScript => "typescript",
            Self::Python => "python",
            Self::Go => "go",
            Self::Java => "java",
            Self::Rust => "rust",
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::CSharp => "csharp",
            Self::Kotlin => "kotlin",
            Self::Dart => "dart",
            Self::Swift => "swift",
            Self::Scala => "scala",
            Self::Zig => "zig",
            Self::Php => "php",
            Self::VBNet => "vbnet",
            Self::ObjectiveC => "objective-c",
        }
    }

    /// Canonical language ID back to the single-language reader's enum.
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "typescript" => Some(Self::TypeScript),
            "python" => Some(Self::Python),
            "go" => Some(Self::Go),
            "java" => Some(Self::Java),
            "rust" => Some(Self::Rust),
            "c" => Some(Self::C),
            "cpp" => Some(Self::Cpp),
            "csharp" => Some(Self::CSharp),
            "kotlin" => Some(Self::Kotlin),
            "dart" => Some(Self::Dart),
            "swift" => Some(Self::Swift),
            "scala" => Some(Self::Scala),
            "zig" => Some(Self::Zig),
            "php" => Some(Self::Php),
            "vbnet" => Some(Self::VBNet),
            "objective-c" => Some(Self::ObjectiveC),
            _ => None,
        }
    }
}

/// Detected source language plus the files read for it.
pub type ProjectSources = (SourceLanguage, Vec<(String, Vec<u8>)>);

/// Read the convertible sources of a project, requiring a single language.
pub fn read_module_sources(path: &std::path::Path) -> Result<ProjectSources, ProjectError> {
    let typescript = read_typescript_sources(path)?;
    let python = read_python_sources(path)?;
    let go = read_go_sources(path)?;
    let java = read_java_sources(path)?;
    let rust = read_rust_sources(path)?;
    let c = read_c_sources(path)?;
    let cpp = read_cpp_sources(path)?;
    let csharp = read_csharp_sources(path)?;
    let kotlin = read_kotlin_sources(path)?;
    let dart = read_dart_sources(path)?;
    let swift = read_swift_sources(path)?;
    let scala = read_scala_sources(path)?;
    let zig = read_zig_sources(path)?;
    let php = read_php_sources(path)?;
    let vbnet = read_vbnet_sources(path)?;
    let objc = read_objc_sources(path)?;
    let present = [
        (SourceLanguage::TypeScript, typescript),
        (SourceLanguage::Python, python),
        (SourceLanguage::Go, go),
        (SourceLanguage::Java, java),
        (SourceLanguage::Rust, rust),
        (SourceLanguage::C, c),
        (SourceLanguage::Cpp, cpp),
        (SourceLanguage::CSharp, csharp),
        (SourceLanguage::Kotlin, kotlin),
        (SourceLanguage::Dart, dart),
        (SourceLanguage::Swift, swift),
        (SourceLanguage::Scala, scala),
        (SourceLanguage::Zig, zig),
        (SourceLanguage::Php, php),
        (SourceLanguage::VBNet, vbnet),
        (SourceLanguage::ObjectiveC, objc),
    ]
    .into_iter()
    .filter(|(_, sources)| !sources.is_empty())
    .collect::<Vec<_>>();
    let mut present = present;
    match present.len() {
        0 => Err(ProjectError::Scan(
            "no TypeScript, Python, Go, Java, Rust, C, C++, C#, Kotlin, Dart, Swift, Scala, Zig, PHP, VB.NET or Objective-C source files were found"
                .to_string(),
        )),
        1 => Ok(present.remove(0)),
        _ => Err(ProjectError::Unsupported(
            "a project containing several source languages needs an explicit source language"
                .to_string(),
        )),
    }
}

const MAX_DIRECTORY_ENTRIES: usize = 500_000;
const MAX_PACKAGE_MANIFEST_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SYNTAX_SOURCE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_WORKSPACE_PATTERNS: usize = 10_000;
const MAX_WORKSPACE_PATTERN_CHECKS: usize = 2_000_000;
const MAX_WORKSPACE_PATTERN_WORK: usize = 50_000_000;
const MAX_WORKSPACE_PATTERN_BYTES: usize = 4096;

struct WorkspacePattern {
    source: String,
    base: String,
    pattern: String,
    excluded: bool,
}

#[derive(Debug)]
pub enum ProjectError {
    MissingPath(String),
    UnsafePath,
    Scan(String),
    Unsupported(String),
    Io(std::io::Error),
}

impl std::fmt::Display for ProjectError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingPath(path) => write!(formatter, "path does not exist: {path}"),
            Self::UnsafePath => formatter.write_str("path is outside the allowed root"),
            Self::Scan(message) => write!(formatter, "directory traversal failed: {message}"),
            Self::Unsupported(message) => write!(formatter, "unsupported construct: {message}"),
            Self::Io(error) => write!(formatter, "I/O error: {error}"),
        }
    }
}

impl std::error::Error for ProjectError {}

impl From<std::io::Error> for ProjectError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Deepest syntax nesting the frontends lower. The lowering recurses once per nesting level,
/// so unbounded depth would overflow the stack on hostile input.
pub(crate) const MAX_SYNTAX_DEPTH: usize = 200;

/// One reusable syntax tree, keyed by grammar and source path.
struct CachedParseTree {
    grammar: &'static str,
    path: String,
    /// The text this tree was parsed from, needed to compute the next edit.
    source: Vec<u8>,
    tree: tree_sitter::Tree,
}

/// Bounded process-global cache of the last tree parsed for each source file.
///
/// Tree-sitter can re-parse a changed file starting from its previous tree.
/// This cache is a pure optimization: the result of a parse is always a
/// complete tree for the new text, and every semantic stage (imports,
/// symbols, lowering) runs again on the fresh trees, so a changed export
/// invalidates dependent modules even when their own trees were reused.
const MAX_CACHED_PARSE_TREES: usize = 64;

static CACHED_PARSE_TREES: std::sync::OnceLock<
    std::sync::Mutex<std::collections::VecDeque<CachedParseTree>>,
> = std::sync::OnceLock::new();

fn cached_parse_trees() -> &'static std::sync::Mutex<std::collections::VecDeque<CachedParseTree>> {
    CACHED_PARSE_TREES.get_or_init(|| std::sync::Mutex::new(std::collections::VecDeque::new()))
}

/// Takes the cached tree for `path` when it was produced by `grammar`.
pub(crate) fn take_cached_parse_tree(
    grammar: &'static str,
    path: &str,
) -> Option<(Vec<u8>, tree_sitter::Tree)> {
    let mut entries = cached_parse_trees().lock().ok()?;
    let position = entries
        .iter()
        .position(|entry| entry.grammar == grammar && entry.path == path)?;
    entries
        .remove(position)
        .map(|entry| (entry.source, entry.tree))
}

/// Stores `tree` as the most recently used tree for `path`.
pub(crate) fn store_cached_parse_tree(
    grammar: &'static str,
    path: &str,
    source: Vec<u8>,
    tree: tree_sitter::Tree,
) {
    let Ok(mut entries) = cached_parse_trees().lock() else {
        return;
    };
    if let Some(position) = entries
        .iter()
        .position(|entry| entry.grammar == grammar && entry.path == path)
    {
        entries.remove(position);
    }
    while entries.len() >= MAX_CACHED_PARSE_TREES {
        entries.pop_front();
    }
    entries.push_back(CachedParseTree {
        grammar,
        path: path.to_string(),
        source,
        tree,
    });
}

/// Parses `source`, reusing this file's previous tree when one is cached.
///
/// The previous tree is first informed of the text change through
/// [`tree_sitter::Tree::edit`]; without that edit the parser could reuse a
/// subtree for shifted text and return a wrong tree (proven by
/// `incremental_parse_reuse_never_changes_the_ir`). Every semantic stage runs
/// again on the returned tree, so import/export changes in one file still
/// invalidate dependent modules.
pub(crate) fn parse_with_cached_tree(
    parser: &mut tree_sitter::Parser,
    grammar: &'static str,
    path: &str,
    source: &[u8],
) -> Option<tree_sitter::Tree> {
    let old_tree = take_cached_parse_tree(grammar, path).map(|(old_source, mut tree)| {
        if let Some(edit) = input_edit(&old_source, source) {
            tree.edit(&edit);
        }
        tree
    });
    let tree = parser.parse(source, old_tree.as_ref())?;
    store_cached_parse_tree(grammar, path, source.to_vec(), tree.clone());
    Some(tree)
}

/// The minimal edit turning `old` into `new`: the unchanged prefix and suffix
/// stay, everything between them is replaced. `None` when the texts are equal.
fn input_edit(old: &[u8], new: &[u8]) -> Option<tree_sitter::InputEdit> {
    if old == new {
        return None;
    }
    let limit = old.len().min(new.len());
    let mut prefix = 0;
    while prefix < limit && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < limit - prefix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
        suffix += 1;
    }
    let point = |bytes: &[u8], offset: usize| {
        let mut row = 0;
        let mut column = 0;
        for byte in &bytes[..offset] {
            if *byte == b'\n' {
                row += 1;
                column = 0;
            } else {
                column += 1;
            }
        }
        tree_sitter::Point { row, column }
    };
    Some(tree_sitter::InputEdit {
        start_byte: prefix,
        old_end_byte: old.len() - suffix,
        new_end_byte: new.len() - suffix,
        start_position: point(old, prefix),
        old_end_position: point(old, old.len() - suffix),
        new_end_position: point(new, new.len() - suffix),
    })
}

/// Forgets every cached tree so tests can compare a cold parse with a reused one.
#[cfg(test)]
pub(crate) fn clear_cached_parse_trees() {
    if let Ok(mut entries) = cached_parse_trees().lock() {
        entries.clear();
    }
}

/// Iterative (non-recursive) depth check of a syntax tree.
pub(crate) fn syntax_depth_exceeded(root: tree_sitter::Node<'_>) -> bool {
    let mut cursor = root.walk();
    let mut depth = 0usize;
    loop {
        if cursor.goto_first_child() {
            depth += 1;
            if depth > MAX_SYNTAX_DEPTH {
                return true;
            }
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return false;
            }
            depth -= 1;
        }
    }
}

pub fn canonicalize_root(path: &Path) -> Result<PathBuf, ProjectError> {
    if !path.exists() {
        return Err(ProjectError::MissingPath(path.display().to_string()));
    }
    path.canonicalize().map_err(ProjectError::Io)
}

pub(crate) fn is_ignored_component(name: &str) -> bool {
    name.starts_with(".universal-staging-")
        || name.starts_with(".universal-dto-staging-")
        || matches!(
            name,
            ".git"
                | "node_modules"
                | "target"
                | "dist"
                | "build"
                | ".next"
                | "__pycache__"
                | ".venv"
                | "vendor"
        )
}

fn evidence(path: &Path, kind: &str, value: &str, confidence: u8) -> Evidence {
    Evidence {
        kind: kind.to_string(),
        value: value.to_string(),
        path: path.to_string_lossy().replace('\\', "/"),
        confidence,
    }
}

fn collect_cargo_dependency_names(manifest: &toml::Value, dependencies: &mut BTreeSet<String>) {
    fn collect_scope(scope: &toml::Value, dependencies: &mut BTreeSet<String>) {
        for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
            if let Some(entries) = scope.get(section).and_then(toml::Value::as_table) {
                for (alias, specification) in entries {
                    let name = specification
                        .get("package")
                        .and_then(toml::Value::as_str)
                        .unwrap_or(alias);
                    dependencies.insert(name.to_string());
                }
            }
        }
    }

    collect_scope(manifest, dependencies);
    if let Some(workspace) = manifest.get("workspace") {
        collect_scope(workspace, dependencies);
    }
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        for target in targets.values() {
            collect_scope(target, dependencies);
        }
    }
}

fn resolve_relative_manifest_path(
    source_manifest: &str,
    dependency_path: &str,
    target_manifest_name: &str,
) -> Option<String> {
    let dependency_path = Path::new(dependency_path);
    if dependency_path.is_absolute() {
        return None;
    }
    let source_directory = Path::new(source_manifest)
        .parent()
        .unwrap_or_else(|| Path::new(""));
    let target_manifest = source_directory
        .join(dependency_path)
        .join(target_manifest_name);
    let mut components = Vec::new();
    for component in target_manifest.components() {
        match component {
            std::path::Component::Normal(value) => {
                components.push(value.to_str()?.to_string());
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                components.pop()?;
            }
            std::path::Component::RootDir | std::path::Component::Prefix(_) => return None,
        }
    }
    Some(components.join("/"))
}

fn resolve_cargo_manifest_path(source_manifest: &str, dependency_path: &str) -> Option<String> {
    resolve_relative_manifest_path(source_manifest, dependency_path, "Cargo.toml")
}

fn collect_cargo_local_dependency_paths(
    manifest: &toml::Value,
    source_manifest: &str,
    paths: &mut Vec<(String, String, String)>,
) {
    fn collect_scope(
        scope: &toml::Value,
        source_manifest: &str,
        paths: &mut Vec<(String, String, String)>,
    ) {
        for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
            if let Some(entries) = scope.get(section).and_then(toml::Value::as_table) {
                for (alias, specification) in entries {
                    let Some(dependency_path) =
                        specification.get("path").and_then(toml::Value::as_str)
                    else {
                        continue;
                    };
                    let Some(target_manifest) =
                        resolve_cargo_manifest_path(source_manifest, dependency_path)
                    else {
                        continue;
                    };
                    let dependency = specification
                        .get("package")
                        .and_then(toml::Value::as_str)
                        .unwrap_or(alias)
                        .to_string();
                    paths.push((source_manifest.to_string(), target_manifest, dependency));
                }
            }
        }
    }

    collect_scope(manifest, source_manifest, paths);
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        for target in targets.values() {
            collect_scope(target, source_manifest, paths);
        }
    }
}

fn add_python_requirement(requirement: &str, dependencies: &mut BTreeSet<String>) {
    let requirement = requirement.trim();
    if requirement.is_empty()
        || requirement.starts_with('#')
        || requirement.starts_with('-')
        || requirement.starts_with("git+")
        || requirement.starts_with("http://")
        || requirement.starts_with("https://")
    {
        return;
    }

    let name = requirement
        .chars()
        .take_while(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
        .collect::<String>();
    if name
        .chars()
        .any(|character| character.is_ascii_alphanumeric())
    {
        dependencies.insert(name);
    }
}

fn collect_python_dependency_names(manifest: &toml::Value, dependencies: &mut BTreeSet<String>) {
    if let Some(project) = manifest.get("project") {
        if let Some(items) = project.get("dependencies").and_then(toml::Value::as_array) {
            for requirement in items.iter().filter_map(toml::Value::as_str) {
                add_python_requirement(requirement, dependencies);
            }
        }
        if let Some(optional) = project
            .get("optional-dependencies")
            .and_then(toml::Value::as_table)
        {
            for requirements in optional.values().filter_map(toml::Value::as_array) {
                for requirement in requirements.iter().filter_map(toml::Value::as_str) {
                    add_python_requirement(requirement, dependencies);
                }
            }
        }
    }
    if let Some(poetry_dependencies) = manifest
        .get("tool")
        .and_then(|tool| tool.get("poetry"))
        .and_then(|poetry| poetry.get("dependencies"))
        .and_then(toml::Value::as_table)
    {
        for (alias, specification) in poetry_dependencies {
            if alias == "python" {
                continue;
            }
            let name = specification
                .get("package")
                .and_then(toml::Value::as_str)
                .unwrap_or(alias);
            dependencies.insert(name.to_string());
        }
    }
}

fn collect_poetry_local_dependency_paths(
    manifest: &toml::Value,
    source_manifest: &str,
    paths: &mut Vec<(String, String, String)>,
) {
    fn collect_dependencies(
        dependencies: Option<&toml::Value>,
        source_manifest: &str,
        paths: &mut Vec<(String, String, String)>,
    ) {
        let Some(dependencies) = dependencies.and_then(toml::Value::as_table) else {
            return;
        };
        for (alias, specification) in dependencies {
            let Some(dependency_path) = specification.get("path").and_then(toml::Value::as_str)
            else {
                continue;
            };
            let Some(target_manifest) =
                resolve_relative_manifest_path(source_manifest, dependency_path, "pyproject.toml")
            else {
                continue;
            };
            let dependency = specification
                .get("package")
                .and_then(toml::Value::as_str)
                .unwrap_or(alias)
                .to_string();
            paths.push((source_manifest.to_string(), target_manifest, dependency));
        }
    }

    let Some(poetry) = manifest.get("tool").and_then(|tool| tool.get("poetry")) else {
        return;
    };
    collect_dependencies(poetry.get("dependencies"), source_manifest, paths);
    collect_dependencies(poetry.get("dev-dependencies"), source_manifest, paths);
    if let Some(groups) = poetry.get("group").and_then(toml::Value::as_table) {
        for group in groups.values() {
            collect_dependencies(group.get("dependencies"), source_manifest, paths);
        }
    }
}

fn collect_python_project_local_dependency_paths(
    manifest: &toml::Value,
    source_manifest: &str,
    paths: &mut Vec<(String, String, String)>,
) {
    if let Some(project) = manifest.get("project") {
        if let Some(requirements) = project.get("dependencies").and_then(toml::Value::as_array) {
            for requirement in requirements.iter().filter_map(toml::Value::as_str) {
                let Some((name, reference)) = requirement.split_once("@") else {
                    continue;
                };
                let reference = reference.trim();
                if let Some(path) = reference.strip_prefix("file:") {
                    let path = path.trim();
                    if let Some(target) =
                        resolve_relative_manifest_path(source_manifest, path, "pyproject.toml")
                    {
                        paths.push((source_manifest.to_string(), target, name.trim().to_string()));
                    }
                }
            }
        }
    }
    collect_poetry_local_dependency_paths(manifest, source_manifest, paths);
}

fn workspace_pattern(
    source: &str,
    base: &str,
    pattern: &str,
    excluded: bool,
) -> Result<WorkspacePattern, ProjectError> {
    let pattern = pattern.replace('\\', "/");
    let pattern = pattern.trim_start_matches("./");
    let pattern = if pattern == "." { "" } else { pattern };
    if pattern.starts_with('/')
        || pattern
            .split('/')
            .any(|segment| matches!(segment, "." | ".."))
    {
        return Err(ProjectError::Scan(format!(
            "workspace member pattern must be project-relative: {pattern}"
        )));
    }
    if pattern.len() > MAX_WORKSPACE_PATTERN_BYTES || pattern.split('/').count() > 256 {
        return Err(ProjectError::Scan(
            "workspace member pattern exceeds the supported complexity limit".to_string(),
        ));
    }
    if pattern
        .chars()
        .any(|character| matches!(character, '[' | ']' | '{' | '}'))
    {
        return Err(ProjectError::Scan(format!(
            "unsupported workspace glob syntax in pattern: {pattern}"
        )));
    }
    Ok(WorkspacePattern {
        source: source.to_string(),
        base: base.to_string(),
        pattern: pattern.to_string(),
        excluded,
    })
}

fn strip_yaml_comment(line: &str) -> &str {
    let mut quote = None;
    let mut escaped = false;
    let mut characters = line.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, character) {
            (Some('"'), '\\') => escaped = true,
            (Some('\''), '\'') if characters.peek().is_some_and(|(_, next)| *next == '\'') => {
                characters.next();
            }
            (Some(active), value) if active == value => quote = None,
            (None, '\'' | '"') => quote = Some(character),
            (None, '#')
                if index == 0
                    || line[..index]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_whitespace) =>
            {
                return line[..index].trim_end();
            }
            _ => {}
        }
    }
    line.trim_end()
}

fn parse_yaml_string_scalar(value: &str, path: &str) -> Result<String, ProjectError> {
    let value = value.trim();
    if value.starts_with('\'') {
        if value.len() < 2 || !value.ends_with('\'') {
            return Err(ProjectError::Scan(format!(
                "invalid pnpm workspace scalar in {path}"
            )));
        }
        return Ok(value[1..value.len() - 1].replace("''", "'"));
    }
    if value.starts_with('"') {
        return serde_json::from_str::<String>(value).map_err(|error| {
            ProjectError::Scan(format!("invalid pnpm workspace scalar in {path}: {error}"))
        });
    }
    if value.is_empty()
        || value.chars().next().is_some_and(|character| {
            matches!(
                character,
                '!' | '&' | '*' | '{' | '[' | ']' | '}' | '|' | '>' | '@' | '`'
            )
        })
        || value.contains(": ")
    {
        return Err(ProjectError::Scan(format!(
            "unsupported pnpm workspace scalar in {path}: {value}"
        )));
    }
    Ok(value.to_string())
}

fn parse_yaml_string_list(value: &str, path: &str) -> Result<Vec<String>, ProjectError> {
    let value = value.trim();
    if value == "[]" {
        return Ok(Vec::new());
    }
    if !value.starts_with('[') || !value.ends_with(']') {
        return Err(ProjectError::Scan(format!(
            "unsupported inline packages list in pnpm workspace manifest {path}"
        )));
    }

    let contents = &value[1..value.len() - 1];
    let mut items = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let mut escaped = false;
    let mut characters = contents.char_indices().peekable();
    while let Some((index, character)) = characters.next() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, character) {
            (Some('"'), '\\') => escaped = true,
            (Some('\''), '\'') if characters.peek().is_some_and(|(_, next)| *next == '\'') => {
                characters.next();
            }
            (Some(active), value) if active == value => quote = None,
            (None, '\'' | '"') => quote = Some(character),
            (None, ',') => {
                items.push(parse_yaml_string_scalar(&contents[start..index], path)?);
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }
    if quote.is_some() {
        return Err(ProjectError::Scan(format!(
            "unterminated quoted scalar in pnpm workspace manifest {path}"
        )));
    }
    if !contents.trim().is_empty() {
        items.push(parse_yaml_string_scalar(&contents[start..], path)?);
    }
    Ok(items)
}

fn parse_pnpm_workspace_patterns(text: &str, path: &str) -> Result<Vec<String>, ProjectError> {
    let mut patterns = Vec::new();
    let mut in_packages = false;
    let mut saw_packages = false;
    for line in text.lines() {
        if line
            .chars()
            .take_while(|character| matches!(character, ' ' | '\t'))
            .any(|character| character == '\t')
        {
            return Err(ProjectError::Scan(format!(
                "tabs are unsupported in pnpm workspace manifest {path}"
            )));
        }
        let line = strip_yaml_comment(line);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 0 {
            if let Some(value) = trimmed.strip_prefix("packages:") {
                if saw_packages {
                    return Err(ProjectError::Scan(format!(
                        "duplicate packages key in pnpm workspace manifest {path}"
                    )));
                }
                saw_packages = true;
                let value = value.trim();
                if value.is_empty() {
                    in_packages = true;
                } else if value.starts_with('[') && value.ends_with(']') {
                    patterns = parse_yaml_string_list(value, path)?;
                } else {
                    return Err(ProjectError::Scan(format!(
                        "unsupported packages value in pnpm workspace manifest {path}"
                    )));
                }
            } else {
                in_packages = false;
            }
            continue;
        }
        if !in_packages {
            continue;
        }
        let Some(item) = trimmed.strip_prefix("- ") else {
            return Err(ProjectError::Scan(format!(
                "unsupported packages list item in pnpm workspace manifest {path}"
            )));
        };
        patterns.push(parse_yaml_string_scalar(item, path)?);
    }
    Ok(patterns)
}

fn workspace_manifest_base(manifest_path: &str) -> String {
    Path::new(manifest_path)
        .parent()
        .and_then(Path::to_str)
        .filter(|parent| *parent != ".")
        .unwrap_or("")
        .replace('\\', "/")
}

fn glob_segment_matches(pattern: &str, value: &str) -> bool {
    let pattern = pattern.chars().collect::<Vec<_>>();
    let value = value.chars().collect::<Vec<_>>();
    let (mut pattern_index, mut value_index) = (0, 0);
    let mut star_index = None;
    let mut retry_value_index = 0;

    while value_index < value.len() {
        if pattern.get(pattern_index) == Some(&'?')
            || pattern.get(pattern_index) == Some(&value[value_index])
        {
            pattern_index += 1;
            value_index += 1;
        } else if pattern.get(pattern_index) == Some(&'*') {
            star_index = Some(pattern_index);
            pattern_index += 1;
            retry_value_index = value_index;
        } else if let Some(star_index) = star_index {
            retry_value_index += 1;
            value_index = retry_value_index;
            pattern_index = star_index + 1;
        } else {
            return false;
        }
    }

    pattern[pattern_index..]
        .iter()
        .all(|character| *character == '*')
}

fn workspace_path_matches(pattern: &str, path: &str) -> bool {
    let pattern = pattern
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    let path = path
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if path.len() > 512 {
        return false;
    }

    let mut previous = vec![false; path.len() + 1];
    previous[0] = true;
    for segment in pattern {
        let mut current = vec![false; path.len() + 1];
        if segment == "**" {
            current[0] = previous[0];
            for index in 1..=path.len() {
                current[index] = previous[index] || current[index - 1];
            }
        } else {
            for index in 0..path.len() {
                if previous[index] && glob_segment_matches(segment, path[index]) {
                    current[index + 1] = true;
                }
            }
        }
        previous = current;
    }
    previous[path.len()]
}

fn resolve_workspace_members(
    candidates: &BTreeSet<String>,
    patterns: &[WorkspacePattern],
) -> Result<Vec<String>, ProjectError> {
    if patterns.len() > MAX_WORKSPACE_PATTERNS {
        return Err(ProjectError::Scan(format!(
            "workspace declarations exceed the {MAX_WORKSPACE_PATTERNS}-pattern limit"
        )));
    }
    let mut pattern_groups = BTreeMap::<&str, Vec<&WorkspacePattern>>::new();
    for pattern in patterns {
        pattern_groups
            .entry(&pattern.source)
            .or_default()
            .push(pattern);
    }
    let mut checks = 0usize;
    let mut work = 0usize;
    let mut members = Vec::new();
    for candidate in candidates {
        let directory = workspace_manifest_base(candidate);
        let mut is_member = false;
        for source_patterns in pattern_groups.values() {
            let mut included = false;
            let mut excluded = false;
            for pattern in source_patterns {
                checks += 1;
                if checks > MAX_WORKSPACE_PATTERN_CHECKS {
                    return Err(ProjectError::Scan(format!(
                            "workspace resolution exceeds the {MAX_WORKSPACE_PATTERN_CHECKS}-check limit"
                        )));
                }
                let full_pattern = if pattern.base.is_empty() {
                    pattern.pattern.clone()
                } else if pattern.pattern.is_empty() {
                    pattern.base.clone()
                } else {
                    format!("{}/{}", pattern.base, pattern.pattern)
                };
                let pattern_segments = full_pattern.split('/').count().saturating_add(1);
                let path_segments = directory.split('/').count().saturating_add(1);
                work = work.saturating_add(pattern_segments.saturating_mul(path_segments));
                if work > MAX_WORKSPACE_PATTERN_WORK {
                    return Err(ProjectError::Scan(format!(
                        "workspace resolution exceeds the {MAX_WORKSPACE_PATTERN_WORK}-unit complexity limit"
                    )));
                }
                if workspace_path_matches(&full_pattern, &directory) {
                    if pattern.excluded {
                        excluded = true;
                    } else {
                        included = true;
                    }
                }
            }
            if included && !excluded {
                is_member = true;
                break;
            }
        }
        if is_member {
            members.push(candidate.clone());
        }
    }
    Ok(members)
}

pub fn analyze_project(path: &Path) -> Result<ProjectAnalysis, ProjectError> {
    let root = canonicalize_root(path)?;
    let mut technologies = Vec::<Technology>::new();
    let mut dependencies = BTreeSet::new();
    let mut ignored = BTreeSet::new();
    let skipped_directories = RefCell::new(BTreeSet::new());
    let mut candidate_projects = BTreeSet::new();
    let mut workspace_manifests = BTreeSet::new();
    let mut workspace_patterns = Vec::new();
    let mut local_dependency_paths = Vec::new();
    let mut package_manifest_names = BTreeMap::<String, BTreeSet<String>>::new();
    let mut workspace_package_dependencies = Vec::<(String, String)>::new();
    let mut files_scanned = 0usize;
    let mut entries_scanned = 0usize;

    let walker = WalkDir::new(&root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let ignored_dir = entry.file_type().is_dir()
                && entry.file_name().to_str().is_some_and(is_ignored_component);
            if ignored_dir {
                skipped_directories
                    .borrow_mut()
                    .insert(entry.file_name().to_string_lossy().to_string());
            }
            !ignored_dir
        });
    for entry in walker {
        entries_scanned += 1;
        if entries_scanned > MAX_DIRECTORY_ENTRIES {
            return Err(ProjectError::Scan(format!(
                "project exceeds the {MAX_DIRECTORY_ENTRIES} directory-entry scan limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        let rel = entry.path().strip_prefix(&root).unwrap_or(entry.path());
        if entry.file_type().is_symlink() {
            ignored.insert("symlinks".to_string());
            continue;
        }
        let name = match entry.file_name().to_str() {
            Some(v) => v,
            None => continue,
        };
        if entry.file_type().is_file() {
            files_scanned += 1;
            let lower = name.to_ascii_lowercase();
            match lower.as_str() {
                "package.json" => {
                    if entry
                        .metadata()
                        .map_err(|error| ProjectError::Scan(error.to_string()))?
                        .len()
                        > MAX_PACKAGE_MANIFEST_BYTES
                    {
                        return Err(ProjectError::Scan(format!(
                            "package manifest exceeds the {MAX_PACKAGE_MANIFEST_BYTES}-byte limit: {}",
                            rel.display()
                        )));
                    }
                    let source_manifest = rel.to_string_lossy().replace('\\', "/");
                    candidate_projects.insert(source_manifest.clone());
                    technologies.push(Technology {
                        name: "JavaScript/TypeScript".to_string(),
                        category: "language".to_string(),
                        evidence: vec![evidence(rel, "manifest", "package.json", 85)],
                    });
                    let text = fs::read_to_string(entry.path())?;
                    let json =
                        serde_json::from_str::<serde_json::Value>(&text).map_err(|error| {
                            ProjectError::Scan(format!(
                                "invalid package manifest {}: {error}",
                                rel.display()
                            ))
                        })?;
                    if let Some(workspace_packages) = json.get("workspaces").and_then(|value| {
                        value
                            .as_array()
                            .or_else(|| value.get("packages").and_then(serde_json::Value::as_array))
                    }) {
                        let source = rel.to_string_lossy().replace('\\', "/");
                        workspace_manifests.insert(source.clone());
                        let base = workspace_manifest_base(&rel.to_string_lossy());
                        for package in workspace_packages.iter().filter_map(|value| value.as_str())
                        {
                            let (excluded, pattern) = package
                                .strip_prefix('!')
                                .map_or((false, package), |pattern| (true, pattern));
                            workspace_patterns
                                .push(workspace_pattern(&source, &base, pattern, excluded)?);
                        }
                    }
                    if let Some(name) = json.get("name").and_then(|value| value.as_str()) {
                        package_manifest_names
                            .entry(name.to_string())
                            .or_default()
                            .insert(source_manifest.clone());
                    }
                    let mut package_dependencies = BTreeSet::new();
                    for section in [
                        "dependencies",
                        "devDependencies",
                        "optionalDependencies",
                        "peerDependencies",
                    ] {
                        if let Some(map) = json.get(section).and_then(|value| value.as_object()) {
                            package_dependencies.extend(map.keys().cloned());
                            for (dependency, specification) in map {
                                let Some(specification) = specification.as_str() else {
                                    continue;
                                };
                                if specification.starts_with("workspace:") {
                                    workspace_package_dependencies
                                        .push((source_manifest.clone(), dependency.clone()));
                                }
                                if let Some(path) = specification
                                    .strip_prefix("file:")
                                    .or_else(|| specification.strip_prefix("link:"))
                                    .or_else(|| specification.strip_prefix("portal:"))
                                {
                                    if let Some(target_manifest) = resolve_relative_manifest_path(
                                        &source_manifest,
                                        path,
                                        "package.json",
                                    ) {
                                        local_dependency_paths.push((
                                            source_manifest.clone(),
                                            target_manifest,
                                            dependency.clone(),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    dependencies.extend(package_dependencies.iter().cloned());
                    for (package, framework) in [
                        ("react", "React"),
                        ("next", "Next.js"),
                        ("vue", "Vue"),
                        ("nuxt", "Nuxt"),
                        ("svelte", "Svelte"),
                        ("@sveltejs/kit", "SvelteKit"),
                        ("@angular/core", "Angular"),
                        ("astro", "Astro"),
                        ("express", "Express"),
                        ("fastify", "Fastify"),
                        ("@nestjs/core", "NestJS"),
                    ] {
                        if package_dependencies.contains(package) {
                            technologies.push(Technology {
                                name: framework.to_string(),
                                category: "framework".to_string(),
                                evidence: vec![evidence(rel, "dependency", package, 95)],
                            });
                        }
                    }
                    if let Some(package_manager) =
                        json.get("packageManager").and_then(|value| value.as_str())
                    {
                        let manager = package_manager.split('@').next().unwrap_or(package_manager);
                        let name = match manager {
                            "npm" => Some("npm"),
                            "pnpm" => Some("pnpm"),
                            "yarn" => Some("Yarn"),
                            "bun" => Some("Bun"),
                            _ => None,
                        };
                        if let Some(name) = name {
                            technologies.push(Technology {
                                name: name.to_string(),
                                category: "build-tool".to_string(),
                                evidence: vec![evidence(
                                    rel,
                                    "package-manager",
                                    package_manager,
                                    100,
                                )],
                            });
                        }
                    }
                }
                "cargo.toml" => {
                    candidate_projects.insert(rel.to_string_lossy().replace('\\', "/"));
                    if entry
                        .metadata()
                        .map_err(|error| ProjectError::Scan(error.to_string()))?
                        .len()
                        > MAX_PACKAGE_MANIFEST_BYTES
                    {
                        return Err(ProjectError::Scan(format!(
                            "Cargo manifest exceeds the {MAX_PACKAGE_MANIFEST_BYTES}-byte limit: {}",
                            rel.display()
                        )));
                    }
                    let text = fs::read_to_string(entry.path())?;
                    let manifest = toml::from_str::<toml::Value>(&text).map_err(|error| {
                        ProjectError::Scan(format!(
                            "invalid Cargo manifest {}: {error}",
                            rel.display()
                        ))
                    })?;
                    collect_cargo_dependency_names(&manifest, &mut dependencies);
                    let source_manifest = rel.to_string_lossy().replace('\\', "/");
                    collect_cargo_local_dependency_paths(
                        &manifest,
                        &source_manifest,
                        &mut local_dependency_paths,
                    );
                    if manifest
                        .get("workspace")
                        .and_then(toml::Value::as_table)
                        .is_some()
                    {
                        let source = rel.to_string_lossy().replace('\\', "/");
                        workspace_manifests.insert(source.clone());
                        let base = workspace_manifest_base(&rel.to_string_lossy());
                        if let Some(workspace) = manifest.get("workspace") {
                            for (field, excluded) in [("members", false), ("exclude", true)] {
                                if let Some(paths) =
                                    workspace.get(field).and_then(toml::Value::as_array)
                                {
                                    for path in paths.iter().filter_map(toml::Value::as_str) {
                                        workspace_patterns.push(workspace_pattern(
                                            &source, &base, path, excluded,
                                        )?);
                                    }
                                }
                            }
                        }
                    }
                    technologies.push(Technology {
                        name: "Rust".to_string(),
                        category: "language".to_string(),
                        evidence: vec![evidence(rel, "manifest", "Cargo.toml", 100)],
                    });
                    technologies.push(Technology {
                        name: "Cargo".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "manifest", "Cargo.toml", 100)],
                    });
                }
                "pyproject.toml" => {
                    candidate_projects.insert(rel.to_string_lossy().replace('\\', "/"));
                    if entry
                        .metadata()
                        .map_err(|error| ProjectError::Scan(error.to_string()))?
                        .len()
                        > MAX_PACKAGE_MANIFEST_BYTES
                    {
                        return Err(ProjectError::Scan(format!(
                            "Python project manifest exceeds the {MAX_PACKAGE_MANIFEST_BYTES}-byte limit: {}",
                            rel.display()
                        )));
                    }
                    let text = fs::read_to_string(entry.path())?;
                    let manifest = toml::from_str::<toml::Value>(&text).map_err(|error| {
                        ProjectError::Scan(format!(
                            "invalid Python project manifest {}: {error}",
                            rel.display()
                        ))
                    })?;
                    collect_python_dependency_names(&manifest, &mut dependencies);
                    let source_manifest = rel.to_string_lossy().replace('\\', "/");
                    collect_python_project_local_dependency_paths(
                        &manifest,
                        &source_manifest,
                        &mut local_dependency_paths,
                    );
                    technologies.push(Technology {
                        name: "Python".to_string(),
                        category: "language".to_string(),
                        evidence: vec![evidence(rel, "manifest", "pyproject.toml", 100)],
                    });
                }
                name if (name.starts_with("requirements")
                    && (name.ends_with(".txt") || name.ends_with(".in")))
                    || name == "constraints.txt" =>
                {
                    if entry
                        .metadata()
                        .map_err(|error| ProjectError::Scan(error.to_string()))?
                        .len()
                        > MAX_PACKAGE_MANIFEST_BYTES
                    {
                        return Err(ProjectError::Scan(format!(
                            "requirements file exceeds the {MAX_PACKAGE_MANIFEST_BYTES}-byte limit: {}",
                            rel.display()
                        )));
                    }
                    let requirements = fs::read_to_string(entry.path())?;
                    for requirement in requirements.lines() {
                        add_python_requirement(requirement, &mut dependencies);
                    }
                    technologies.push(Technology {
                        name: "Python".to_string(),
                        category: "language".to_string(),
                        evidence: vec![evidence(rel, "manifest", name, 90)],
                    });
                }
                "pnpm-workspace.yaml" => {
                    if entry
                        .metadata()
                        .map_err(|error| ProjectError::Scan(error.to_string()))?
                        .len()
                        > MAX_PACKAGE_MANIFEST_BYTES
                    {
                        return Err(ProjectError::Scan(format!(
                            "pnpm workspace manifest exceeds the {MAX_PACKAGE_MANIFEST_BYTES}-byte limit: {}",
                            rel.display()
                        )));
                    }
                    let source = rel.to_string_lossy().replace('\\', "/");
                    workspace_manifests.insert(source.clone());
                    let text = fs::read_to_string(entry.path())?;
                    let base = workspace_manifest_base(&source);
                    for package in parse_pnpm_workspace_patterns(&text, &source)? {
                        let (excluded, pattern) = package
                            .strip_prefix('!')
                            .map_or((false, package.as_str()), |pattern| (true, pattern));
                        workspace_patterns
                            .push(workspace_pattern(&source, &base, pattern, excluded)?);
                    }
                    technologies.push(Technology {
                        name: "pnpm".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "manifest", "pnpm-workspace.yaml", 100)],
                    });
                }
                "package-lock.json" | "yarn.lock" | "pnpm-lock.yaml" => {
                    let Some(manager) = (match lower.as_str() {
                        "package-lock.json" => Some("npm"),
                        "yarn.lock" => Some("Yarn"),
                        "pnpm-lock.yaml" => Some("pnpm"),
                        _ => None,
                    }) else {
                        continue;
                    };
                    technologies.push(Technology {
                        name: manager.to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "lockfile", name, 95)],
                    });
                }
                "bun.lock" | "bun.lockb" => {
                    technologies.push(Technology {
                        name: "Bun".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "lockfile", name, 95)],
                    });
                }
                "go.mod" => {
                    let source_manifest = rel.to_string_lossy().replace('\\', "/");
                    candidate_projects.insert(source_manifest.clone());
                    let text = fs::read_to_string(entry.path())?;
                    let go = parse_go_mod(&text, &source_manifest)?;
                    for (dependency, _, _) in &go.requires {
                        dependencies.insert(dependency.clone());
                    }
                    technologies.push(Technology {
                        name: "Go".to_string(),
                        category: "language".to_string(),
                        evidence: vec![evidence(rel, "manifest", "go.mod", 100)],
                    });
                    technologies.push(Technology {
                        name: "Go modules".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "manifest", "go.mod", 100)],
                    });
                }
                "go.work" => {
                    let source_manifest = rel.to_string_lossy().replace('\\', "/");
                    workspace_manifests.insert(source_manifest.clone());
                    let text = fs::read_to_string(entry.path())?;
                    parse_go_work(&text, &source_manifest)?;
                    technologies.push(Technology {
                        name: "Go modules".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "manifest", "go.work", 100)],
                    });
                }
                "pom.xml" => {
                    let source_manifest = rel.to_string_lossy().replace('\\', "/");
                    candidate_projects.insert(source_manifest.clone());
                    let text = fs::read_to_string(entry.path())?;
                    let pom = parse_maven_pom(&text, &source_manifest)?;
                    for dependency in &pom.dependencies {
                        if let Some(artifact) = &dependency.artifact {
                            dependencies.insert(artifact.clone());
                        }
                    }
                    technologies.push(Technology {
                        name: "Java/Kotlin".to_string(),
                        category: "language".to_string(),
                        evidence: vec![evidence(rel, "manifest", "pom.xml", 95)],
                    });
                    technologies.push(Technology {
                        name: "Maven".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "manifest", "pom.xml", 100)],
                    });
                }
                "build.gradle" | "build.gradle.kts" => {
                    let source_manifest = rel.to_string_lossy().replace('\\', "/");
                    candidate_projects.insert(source_manifest.clone());
                    let text = fs::read_to_string(entry.path())?;
                    let gradle = parse_gradle(&text, &source_manifest)?;
                    for (_, notation, project_path) in &gradle.dependencies {
                        if project_path.is_some() {
                            continue;
                        }
                        if let Some(artifact) = notation.split(':').nth(1) {
                            dependencies.insert(artifact.to_string());
                        }
                    }
                    technologies.push(Technology {
                        name: "Java/Kotlin".to_string(),
                        category: "language".to_string(),
                        evidence: vec![evidence(rel, "manifest", name, 95)],
                    });
                    technologies.push(Technology {
                        name: "Gradle".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "manifest", name, 100)],
                    });
                }
                "settings.gradle" | "settings.gradle.kts" => {
                    workspace_manifests.insert(rel.to_string_lossy().replace('\\', "/"));
                    technologies.push(Technology {
                        name: "Gradle".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "manifest", name, 100)],
                    });
                }
                "package.swift" => {
                    let source_manifest = rel.to_string_lossy().replace('\\', "/");
                    candidate_projects.insert(source_manifest.clone());
                    let text = fs::read_to_string(entry.path())?;
                    let package = parse_swift_package(&text, &source_manifest)?;
                    for (dependency, ..) in &package.dependencies {
                        dependencies.insert(dependency.clone());
                    }
                    technologies.push(Technology {
                        name: "Swift".to_string(),
                        category: "language".to_string(),
                        evidence: vec![evidence(rel, "manifest", "Package.swift", 100)],
                    });
                    technologies.push(Technology {
                        name: "Swift Package Manager".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "manifest", "Package.swift", 100)],
                    });
                }
                "cmakelists.txt" => {
                    candidate_projects.insert(rel.to_string_lossy().replace('\\', "/"));
                    technologies.push(Technology {
                        name: "CMake".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "build", "CMakeLists.txt", 100)],
                    });
                }
                "meson.build" => {
                    candidate_projects.insert(rel.to_string_lossy().replace('\\', "/"));
                    technologies.push(Technology {
                        name: "Meson".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "build", "meson.build", 100)],
                    });
                }
                "pubspec.yaml" => {
                    let source_manifest = rel.to_string_lossy().replace('\\', "/");
                    candidate_projects.insert(source_manifest.clone());
                    let text = fs::read_to_string(entry.path())?;
                    let pubspec = parse_pubspec(&text, &source_manifest)?;
                    for dependency in &pubspec.dependencies {
                        dependencies.insert(dependency.name.clone());
                    }
                    technologies.push(Technology {
                        name: "Dart".to_string(),
                        category: "language".to_string(),
                        evidence: vec![evidence(rel, "manifest", "pubspec.yaml", 100)],
                    });
                    if pubspec.flutter {
                        technologies.push(Technology {
                            name: "Flutter".to_string(),
                            category: "framework".to_string(),
                            evidence: vec![evidence(rel, "manifest", "flutter", 100)],
                        });
                    }
                }
                "uv.lock" => {
                    technologies.push(Technology {
                        name: "uv".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "lockfile", "uv.lock", 95)],
                    });
                }
                "poetry.lock" => {
                    technologies.push(Technology {
                        name: "Poetry".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "lockfile", "poetry.lock", 95)],
                    });
                }
                name if name.ends_with(".csproj")
                    || name.ends_with(".fsproj")
                    || name.ends_with(".vbproj") =>
                {
                    let source_manifest = rel.to_string_lossy().replace('\\', "/");
                    candidate_projects.insert(source_manifest.clone());
                    let text = fs::read_to_string(entry.path())?;
                    let project = parse_dotnet_project(&text, &source_manifest)?;
                    for (package, _) in &project.packages {
                        dependencies.insert(package.clone());
                    }
                    technologies.push(Technology {
                        name: "C#".to_string(),
                        category: "language".to_string(),
                        evidence: vec![evidence(rel, "manifest", name, 95)],
                    });
                    technologies.push(Technology {
                        name: ".NET".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "manifest", name, 100)],
                    });
                }
                name if name.ends_with(".sln") => {
                    workspace_manifests.insert(rel.to_string_lossy().replace('\\', "/"));
                    technologies.push(Technology {
                        name: ".NET".to_string(),
                        category: "build-tool".to_string(),
                        evidence: vec![evidence(rel, "manifest", name, 100)],
                    });
                }
                _ => {}
            }

            let extension = entry
                .path()
                .extension()
                .and_then(|v| v.to_str())
                .unwrap_or("");
            let language = match extension {
                "ts" | "tsx" => Some(("TypeScript", "typescript")),
                "js" | "jsx" | "mjs" | "cjs" => Some(("JavaScript", "javascript")),
                "rs" => Some(("Rust", "rust")),
                "py" => Some(("Python", "python")),
                "swift" => Some(("Swift", "swift")),
                "java" | "kt" => Some(("Java/Kotlin", "jvm")),
                "cs" => Some(("C#", "dotnet")),
                "go" => Some(("Go", "go")),
                "c" | "h" => Some(("C", "c")),
                "cpp" | "cc" | "cxx" | "hpp" => Some(("C++", "cpp")),
                _ => None,
            };
            if let Some((name, kind)) = language {
                if !technologies
                    .iter()
                    .any(|t| t.name == name && t.category == "language")
                {
                    technologies.push(Technology {
                        name: name.to_string(),
                        category: "language".to_string(),
                        evidence: vec![evidence(rel, "extension", kind, 65)],
                    });
                }
            }
        }
    }
    ignored.extend(skipped_directories.into_inner());

    let mut merged = BTreeMap::<(String, String), Technology>::new();
    for technology in technologies {
        let key = (technology.category.clone(), technology.name.clone());
        let entry = merged.entry(key).or_insert_with(|| Technology {
            name: technology.name,
            category: technology.category,
            evidence: Vec::new(),
        });
        entry.evidence.extend(technology.evidence);
    }
    let mut technologies = merged.into_values().collect::<Vec<_>>();
    for technology in &mut technologies {
        technology.evidence.sort_by(|left, right| {
            (&left.path, &left.kind, &left.value).cmp(&(&right.path, &right.kind, &right.value))
        });
        technology.evidence.dedup();
    }
    let (languages, rest): (Vec<_>, Vec<_>) = technologies
        .into_iter()
        .partition(|t| t.category == "language");
    let frameworks: Vec<_> = rest
        .iter()
        .filter(|t| t.category == "framework")
        .cloned()
        .collect();
    let build_tools: Vec<_> = rest
        .iter()
        .filter(|t| t.category == "build-tool")
        .cloned()
        .collect();
    let workspace_members = resolve_workspace_members(&candidate_projects, &workspace_patterns)?;
    for (source_manifest, dependency) in workspace_package_dependencies {
        if let Some(targets) = package_manifest_names.get(&dependency) {
            if targets.len() == 1 {
                if let Some(target_manifest) = targets.first() {
                    local_dependency_paths.push((
                        source_manifest,
                        target_manifest.clone(),
                        dependency,
                    ));
                }
            }
        }
    }
    let local_dependency_edges = local_dependency_paths
        .into_iter()
        .filter(|(source_manifest, target_manifest, _)| {
            candidate_projects.contains(source_manifest)
                && candidate_projects.contains(target_manifest)
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(
            |(source_manifest, target_manifest, dependency)| ProjectDependencyEdge {
                source_manifest,
                target_manifest,
                dependency,
            },
        )
        .collect();

    Ok(ProjectAnalysis {
        schema_version: SCHEMA_VERSION,
        root: root.to_string_lossy().to_string(),
        languages,
        frameworks,
        build_tools,
        dependencies: dependencies.into_iter().collect(),
        ignored_directories: ignored.into_iter().collect(),
        files_scanned,
        candidate_projects: candidate_projects.into_iter().collect(),
        workspace_manifests: workspace_manifests.into_iter().collect(),
        workspace_members,
        local_dependency_edges,
    })
}

pub fn parse_typescript_syntax(path: &Path) -> Result<SyntaxParseReport, ProjectError> {
    let root = canonicalize_root(path)?;
    let mut files = Vec::new();
    let mut entries = 0usize;
    let walker = WalkDir::new(&root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || !entry.file_type().is_dir()
                || !entry.file_name().to_str().is_some_and(is_ignored_component)
        });
    for entry in walker {
        entries += 1;
        if entries > MAX_DIRECTORY_ENTRIES {
            return Err(ProjectError::Scan(format!(
                "syntax scan exceeds the {MAX_DIRECTORY_ENTRIES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let extension = entry.path().extension().and_then(|value| value.to_str());
        let language = match extension {
            Some("ts") => Some(("typescript", tree_sitter_typescript::LANGUAGE_TYPESCRIPT)),
            Some("tsx") => Some(("tsx", tree_sitter_typescript::LANGUAGE_TSX)),
            _ => None,
        };
        let Some((language_name, grammar)) = language else {
            continue;
        };
        if entry
            .metadata()
            .map_err(|error| ProjectError::Scan(error.to_string()))?
            .len()
            > MAX_SYNTAX_SOURCE_BYTES
        {
            return Err(ProjectError::Scan(format!(
                "TypeScript source exceeds the {MAX_SYNTAX_SOURCE_BYTES}-byte limit: {}",
                entry.path().display()
            )));
        }
        let source = fs::read(entry.path())?;
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&grammar.into())
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        let tree = parser
            .parse(source, None)
            .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
        let root_node = tree.root_node();
        let mut syntax_errors = 0usize;
        fn count_errors(node: tree_sitter::Node<'_>, count: &mut usize) {
            if node.is_error() || node.is_missing() {
                *count += 1;
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                count_errors(child, count);
            }
        }
        count_errors(root_node, &mut syntax_errors);
        let relative = entry
            .path()
            .strip_prefix(&root)
            .unwrap_or(entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        files.push(SyntaxParseFile {
            path: relative,
            language: language_name.to_string(),
            syntax_errors,
            root_kind: root_node.kind().to_string(),
        });
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(SyntaxParseReport {
        schema_version: SCHEMA_VERSION,
        files,
        semantic_analysis: false,
        conversion_supported: false,
        unsupported_note:
            "Tree-sitter syntax facts do not imply symbol resolution, type checking, or conversion."
                .to_string(),
    })
}

pub fn extract_typescript_dtos(path: &Path) -> Result<Vec<TypeScriptDto>, ProjectError> {
    let root = canonicalize_root(path)?;
    let walker = WalkDir::new(&root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || !entry.file_type().is_dir()
                || !entry.file_name().to_str().is_some_and(is_ignored_component)
        });
    let mut sources = Vec::new();
    for (entries, entry) in walker.enumerate() {
        if entries >= MAX_DIRECTORY_ENTRIES {
            return Err(ProjectError::Scan(format!(
                "DTO scan exceeds the {MAX_DIRECTORY_ENTRIES} directory-entry limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let extension = entry.path().extension().and_then(|value| value.to_str());
        if !matches!(extension, Some("ts" | "tsx")) {
            continue;
        }
        let metadata = entry
            .metadata()
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        if metadata.len() > MAX_SYNTAX_SOURCE_BYTES {
            return Err(ProjectError::Scan(format!(
                "TypeScript source exceeds the {MAX_SYNTAX_SOURCE_BYTES}-byte limit"
            )));
        }
        let relative = entry
            .path()
            .strip_prefix(&root)
            .unwrap_or(entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        sources.push((relative, fs::read(entry.path())?));
    }
    sources.sort_by(|left, right| left.0.cmp(&right.0));
    extract_typescript_dtos_from_sources(&sources)
}

pub fn extract_typescript_dtos_from_sources(
    sources: &[(String, Vec<u8>)],
) -> Result<Vec<TypeScriptDto>, ProjectError> {
    fn is_python_identifier(name: &str) -> bool {
        // Keywords are accepted here: they are valid source property names and
        // the Pydantic backend renames them while keeping the source spelling as
        // an alias. Only lexically invalid names are blocked.
        let mut chars = name.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        (first == '_' || first.is_ascii_alphabetic())
            && chars.all(|character| character == '_' || character.is_ascii_alphanumeric())
    }

    fn is_primitive_type(source: &str) -> bool {
        matches!(source.trim(), "string" | "number" | "boolean")
    }

    fn is_supported_dto_type(source: &str) -> bool {
        is_primitive_type(source) || is_python_identifier(source)
    }

    fn is_supported_type(source: &str) -> bool {
        let parts = source
            .split('|')
            .map(str::trim)
            .filter(|part| !matches!(*part, "null" | "undefined"))
            .collect::<Vec<_>>();
        if parts.len() != 1 {
            return false;
        }
        let value = parts[0];
        if is_supported_dto_type(value) {
            return true;
        }
        if let Some(element) = value.strip_suffix("[]") {
            return is_supported_dto_type(element);
        }
        value
            .strip_prefix("Array<")
            .and_then(|element| element.strip_suffix('>'))
            .is_some_and(is_supported_dto_type)
    }

    fn source_span(source_id: &str, node: tree_sitter::Node<'_>) -> SourceSpan {
        SourceSpan {
            source_id: source_id.to_string(),
            start_byte: node.start_byte() as u64,
            end_byte: node.end_byte() as u64,
        }
    }

    fn resolve_relative_import(
        source_id: &str,
        module_specifier: &str,
        source_paths: &BTreeSet<String>,
    ) -> Option<String> {
        if !(module_specifier.starts_with("./") || module_specifier.starts_with("../"))
            || module_specifier.contains('\\')
        {
            return None;
        }
        let parent = Path::new(source_id).parent().unwrap_or(Path::new(""));
        let joined = parent.join(module_specifier);
        let mut components = Vec::new();
        for component in joined.components() {
            match component {
                std::path::Component::CurDir => {}
                std::path::Component::Normal(component) => {
                    components.push(component.to_str()?.to_string());
                }
                std::path::Component::ParentDir => {
                    components.pop()?;
                }
                std::path::Component::Prefix(_) | std::path::Component::RootDir => return None,
            }
        }
        let base = components.join("/");
        if base.is_empty() {
            return None;
        }
        let candidates = match Path::new(&base)
            .extension()
            .and_then(|value| value.to_str())
        {
            Some("ts" | "tsx" | "js" | "mjs") => vec![base],
            Some(_) => return None,
            None => vec![
                format!("{base}.ts"),
                format!("{base}.tsx"),
                format!("{base}.js"),
                format!("{base}.mjs"),
                format!("{base}/index.ts"),
                format!("{base}/index.tsx"),
                format!("{base}/index.js"),
            ],
        };
        let mut matches = candidates
            .into_iter()
            .filter(|candidate| source_paths.contains(candidate));
        let resolved = matches.next()?;
        matches.next().is_none().then_some(resolved)
    }

    fn imports_for_file(
        root: tree_sitter::Node<'_>,
        source: &[u8],
        source_id: &str,
        source_paths: &BTreeSet<String>,
    ) -> Vec<TypeScriptDtoImport> {
        let mut imports = Vec::new();
        let mut root_cursor = root.walk();
        for statement in root.children(&mut root_cursor) {
            if statement.kind() != "import_statement" {
                continue;
            }
            let Some(source_node) = statement.child_by_field_name("source") else {
                continue;
            };
            let raw_specifier = source_node.utf8_text(source).unwrap_or("").trim();
            let Some(quote) = raw_specifier.chars().next() else {
                continue;
            };
            if !matches!(quote, '\'' | '"') || !raw_specifier.ends_with(quote) {
                continue;
            }
            let module_specifier = raw_specifier[1..raw_specifier.len() - 1].to_string();
            let resolved_source_id =
                resolve_relative_import(source_id, &module_specifier, source_paths);
            let mut statement_cursor = statement.walk();
            for clause in statement.children(&mut statement_cursor) {
                if clause.kind() != "import_clause" {
                    continue;
                }
                let mut clause_cursor = clause.walk();
                for named_imports in clause.children(&mut clause_cursor) {
                    if named_imports.kind() != "named_imports" {
                        continue;
                    }
                    let mut named_cursor = named_imports.walk();
                    for specifier in named_imports.children(&mut named_cursor) {
                        if specifier.kind() != "import_specifier" {
                            continue;
                        }
                        let Some(name) = specifier.child_by_field_name("name") else {
                            continue;
                        };
                        let imported_name = name.utf8_text(source).unwrap_or("").trim().to_string();
                        let local_name = specifier
                            .child_by_field_name("alias")
                            .and_then(|alias| alias.utf8_text(source).ok())
                            .unwrap_or(&imported_name)
                            .trim()
                            .to_string();
                        imports.push(TypeScriptDtoImport {
                            local_name,
                            imported_name,
                            module_specifier: module_specifier.clone(),
                            resolved_source_id: resolved_source_id.clone(),
                        });
                    }
                }
            }
        }
        imports
    }

    fn walk_interface(
        node: tree_sitter::Node<'_>,
        source: &[u8],
        source_id: &str,
        imports: &Arc<[TypeScriptDtoImport]>,
        dtos: &mut Vec<TypeScriptDto>,
    ) {
        if node.kind() == "interface_declaration"
            && node
                .parent()
                .is_some_and(|parent| parent.kind() == "export_statement")
        {
            if let Some(name_node) = node.child_by_field_name("name") {
                let name = name_node.utf8_text(source).unwrap_or("").trim().to_string();
                let mut unsupported_declaration = (!is_python_identifier(&name)).then(|| {
                    format!("interface name `{name}` is not a supported Python identifier")
                });
                let mut declaration_cursor = node.walk();
                for child in node.children(&mut declaration_cursor) {
                    if matches!(child.kind(), "extends_type_clause" | "type_parameters") {
                        let reason =
                            format!("interface feature `{}` is not supported", child.kind());
                        unsupported_declaration = Some(match unsupported_declaration {
                            Some(existing) => format!("{existing}; {reason}"),
                            None => reason,
                        });
                    }
                }
                let mut properties = Vec::new();
                if let Some(body) = node.child_by_field_name("body") {
                    let mut cursor = body.walk();
                    for child in body.children(&mut cursor) {
                        if child.kind() == "property_signature" {
                            if let Some(property_name) = child.child_by_field_name("name") {
                                let property_name = property_name
                                    .utf8_text(source)
                                    .unwrap_or("")
                                    .trim()
                                    .to_string();
                                let optional = child
                                    .children(&mut child.walk())
                                    .any(|item| item.kind() == "?");
                                let readonly = child
                                    .children(&mut child.walk())
                                    .any(|item| item.kind() == "readonly");
                                let type_node = child.child_by_field_name("type");
                                let raw_source_type = type_node
                                    .and_then(|type_node| type_node.utf8_text(source).ok())
                                    .unwrap_or("unsupported")
                                    .trim();
                                let source_type = raw_source_type
                                    .strip_prefix(':')
                                    .unwrap_or(raw_source_type)
                                    .trim()
                                    .to_string();
                                let unsupported = if !is_supported_type(&source_type) {
                                    Some(format!("unsupported TypeScript type `{source_type}`"))
                                } else if readonly {
                                    Some("readonly properties are unsupported".to_string())
                                } else if !is_python_identifier(&property_name) {
                                    Some(format!(
                                        "property name `{property_name}` is not a supported Python identifier"
                                    ))
                                } else {
                                    None
                                };
                                properties.push(TypeScriptDtoProperty {
                                    name: property_name,
                                    source_type,
                                    optional,
                                    unsupported,
                                    source_span: Some(source_span(source_id, child)),
                                    type_span: type_node.map(|node| source_span(source_id, node)),
                                });
                            }
                        } else if child.is_named() && child.kind() != "comment" {
                            properties.push(TypeScriptDtoProperty {
                                name: child.kind().to_string(),
                                source_type: child.kind().to_string(),
                                optional: false,
                                unsupported: Some(format!(
                                    "interface member `{}` is not a supported property",
                                    child.kind()
                                )),
                                source_span: Some(source_span(source_id, child)),
                                type_span: None,
                            });
                        }
                    }
                }
                if !name.is_empty() {
                    dtos.push(TypeScriptDto {
                        name,
                        properties,
                        imports: Arc::clone(imports),
                        unsupported: unsupported_declaration,
                        source_span: Some(source_span(source_id, node)),
                    });
                }
            }
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            walk_interface(child, source, source_id, imports, dtos);
        }
    }

    let mut dtos = Vec::new();
    if sources.len() > MAX_DIRECTORY_ENTRIES {
        return Err(ProjectError::Scan(format!(
            "DTO input exceeds the {MAX_DIRECTORY_ENTRIES} file limit"
        )));
    }
    let source_paths = sources
        .iter()
        .filter(|(path, _)| {
            Path::new(path)
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|extension| matches!(extension, "ts" | "tsx"))
        })
        .map(|(path, _)| path.clone())
        .collect::<BTreeSet<_>>();
    for (path, source) in sources {
        if source.len() as u64 > MAX_SYNTAX_SOURCE_BYTES {
            return Err(ProjectError::Scan(format!(
                "TypeScript source exceeds the {MAX_SYNTAX_SOURCE_BYTES}-byte limit: {path}"
            )));
        }
        let extension = Path::new(path).extension().and_then(|value| value.to_str());
        let grammar = match extension {
            Some("ts") => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT),
            Some("tsx") => Some(tree_sitter_typescript::LANGUAGE_TSX),
            _ => None,
        };
        let Some(grammar) = grammar else {
            continue;
        };
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&grammar.into())
            .map_err(|error| ProjectError::Scan(error.to_string()))?;
        let tree = parser
            .parse(source, None)
            .ok_or_else(|| ProjectError::Scan("Tree-sitter produced no syntax tree".to_string()))?;
        if tree.root_node().has_error() {
            return Err(ProjectError::Scan(format!(
                "TypeScript syntax errors block DTO conversion: {}",
                path
            )));
        }
        let imports = Arc::<[TypeScriptDtoImport]>::from(imports_for_file(
            tree.root_node(),
            source,
            path,
            &source_paths,
        ));
        walk_interface(tree.root_node(), source, path, &imports, &mut dtos);
    }
    dtos.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(dtos)
}

fn project_files(path: &Path) -> Result<Vec<(String, PathBuf)>, ProjectError> {
    let canonical = canonicalize_root(path)?;
    let walker = WalkDir::new(&canonical)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || !entry.file_type().is_dir()
                || !entry.file_name().to_str().is_some_and(is_ignored_component)
        });
    let mut files = Vec::new();
    for (entry_count, entry) in walker.enumerate() {
        if entry_count >= MAX_DIRECTORY_ENTRIES {
            return Err(ProjectError::Scan(format!(
                "project exceeds the {MAX_DIRECTORY_ENTRIES} directory-entry scan limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_file() {
            let relative = entry
                .path()
                .strip_prefix(&canonical)
                .unwrap_or(entry.path())
                .to_string_lossy()
                .replace('\\', "/");
            files.push((relative, entry.path().to_path_buf()));
        }
    }
    files.sort_by(|left, right| left.1.cmp(&right.1));
    Ok(files)
}

pub fn file_fingerprint(path: &Path) -> Result<String, ProjectError> {
    let mut hasher = Sha256::new();
    for (relative, file_path) in project_files(path)? {
        hasher.update(relative.as_bytes());
        hasher.update([0]);
        let mut file = fs::File::open(file_path)?;
        let size = file.metadata()?.len();
        hasher.update(size.to_le_bytes());
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn file_manifest(path: &Path) -> Result<BTreeMap<String, String>, ProjectError> {
    let mut manifest = BTreeMap::new();
    for (relative, file_path) in project_files(path)? {
        let mut file = fs::File::open(file_path)?;
        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        manifest.insert(relative, hex::encode(hasher.finalize()));
    }
    Ok(manifest)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectFileChanges {
    pub added_count: usize,
    pub removed_count: usize,
    pub modified_count: usize,
    pub unchanged_count: usize,
    pub added_paths: Vec<String>,
    pub removed_paths: Vec<String>,
    pub modified_paths: Vec<String>,
    pub paths_truncated: bool,
}

pub fn compare_project_files(
    first: &Path,
    second: &Path,
) -> Result<ProjectFileChanges, ProjectError> {
    const MAX_PATH_SAMPLES: usize = 100;
    let first = file_manifest(first)?;
    let second = file_manifest(second)?;
    let mut changes = ProjectFileChanges {
        added_count: 0,
        removed_count: 0,
        modified_count: 0,
        unchanged_count: 0,
        added_paths: Vec::new(),
        removed_paths: Vec::new(),
        modified_paths: Vec::new(),
        paths_truncated: false,
    };

    let paths = first
        .keys()
        .map(String::as_str)
        .chain(second.keys().map(String::as_str))
        .collect::<BTreeSet<_>>();
    for path in paths {
        match (first.get(path), second.get(path)) {
            (None, Some(_)) => {
                changes.added_count += 1;
                if changes.added_paths.len() < MAX_PATH_SAMPLES {
                    changes.added_paths.push(path.to_string());
                } else {
                    changes.paths_truncated = true;
                }
            }
            (Some(_), None) => {
                changes.removed_count += 1;
                if changes.removed_paths.len() < MAX_PATH_SAMPLES {
                    changes.removed_paths.push(path.to_string());
                } else {
                    changes.paths_truncated = true;
                }
            }
            (Some(first_hash), Some(second_hash)) if first_hash != second_hash => {
                changes.modified_count += 1;
                if changes.modified_paths.len() < MAX_PATH_SAMPLES {
                    changes.modified_paths.push(path.to_string());
                } else {
                    changes.paths_truncated = true;
                }
            }
            (Some(_), Some(_)) => changes.unchanged_count += 1,
            (None, None) => {}
        }
    }
    Ok(changes)
}

pub const MANIFEST_INVENTORY_SCHEMA_VERSION: u32 = 1;

/// One dependency discovered from a manifest or lockfile. Nothing here is
/// installed or verified: `resolved_version`/`checksum` are only filled from a
/// checked-in lockfile or hash line that was actually parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestDependency {
    pub ecosystem: String,
    pub name: String,
    pub requirement: Option<String>,
    pub resolved_version: Option<String>,
    /// runtime, dev, build, optional, peer, indirect or platform.
    pub dependency_kind: String,
    /// registry, path, workspace, git, url, sdk or unknown.
    pub source: String,
    pub path: Option<String>,
    pub checksum: Option<String>,
    pub license: Option<String>,
    pub advisory: Option<String>,
    /// Marker/target that restricts the dependency (Python marker, Cargo cfg, ...).
    pub environment: Option<String>,
}

impl ManifestDependency {
    pub fn new(ecosystem: &str, name: impl Into<String>) -> Self {
        Self {
            ecosystem: ecosystem.to_string(),
            name: name.into(),
            requirement: None,
            resolved_version: None,
            dependency_kind: "runtime".to_string(),
            source: "registry".to_string(),
            path: None,
            checksum: None,
            license: None,
            advisory: None,
            environment: None,
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "ecosystem": self.ecosystem,
            "name": self.name,
            "requirement": self.requirement,
            "resolved_version": self.resolved_version,
            "dependency_kind": self.dependency_kind,
            "source": self.source,
            "path": self.path,
            "checksum": self.checksum,
            "license": self.license,
            "advisory": self.advisory,
            "environment": self.environment,
        })
    }
}

/// One package (or workspace) declared by a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestPackage {
    pub ecosystem: String,
    pub name: String,
    pub version: Option<String>,
    pub manifest: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestRecord {
    /// maven, gradle, go, dotnet, swift, cmake, meson, dart, bun, npm, python, ...
    pub ecosystem: String,
    /// package, workspace, lockfile, solution, module or build.
    pub kind: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyEdge {
    /// Package identity (`ecosystem:name@version`) or manifest path for local edges.
    pub from: String,
    pub to: String,
    /// resolved, declared or local.
    pub kind: String,
}

impl DependencyEdge {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "from": self.from, "to": self.to, "kind": self.kind })
    }
}

/// Bounded, read-only inventory of the manifests in a project tree.
///
/// It never executes a package manager and never installs anything. Lockfile
/// data only fills versions/checksums that were literally present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestInventory {
    pub schema_version: u32,
    pub manifests: Vec<ManifestRecord>,
    pub packages: Vec<ManifestPackage>,
    pub dependencies: Vec<ManifestDependency>,
    pub dependency_edges: Vec<DependencyEdge>,
    pub local_edges: Vec<ProjectDependencyEdge>,
    /// Cycles between local (path/workspace) packages, each a sorted path list.
    pub cycles: Vec<Vec<String>>,
    /// Explicitly unsupported manifest shapes or unmodeled information.
    pub unsupported: Vec<String>,
}

impl Default for ManifestInventory {
    fn default() -> Self {
        Self {
            schema_version: MANIFEST_INVENTORY_SCHEMA_VERSION,
            manifests: Vec::new(),
            packages: Vec::new(),
            dependencies: Vec::new(),
            dependency_edges: Vec::new(),
            local_edges: Vec::new(),
            cycles: Vec::new(),
            unsupported: Vec::new(),
        }
    }
}

impl ManifestInventory {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "schema_version": self.schema_version,
            "manifests": self.manifests.iter().map(|record| serde_json::json!({
                "ecosystem": record.ecosystem,
                "kind": record.kind,
                "path": record.path,
            })).collect::<Vec<_>>(),
            "packages": self.packages.iter().map(|package| serde_json::json!({
                "ecosystem": package.ecosystem,
                "name": package.name,
                "version": package.version,
                "manifest": package.manifest,
            })).collect::<Vec<_>>(),
            "dependencies": self.dependencies.iter().map(ManifestDependency::to_json).collect::<Vec<_>>(),
            "dependency_edges": self.dependency_edges.iter().map(DependencyEdge::to_json).collect::<Vec<_>>(),
            "local_edges": self.local_edges.iter().map(|edge| serde_json::json!({
                "source_manifest": edge.source_manifest,
                "target_manifest": edge.target_manifest,
                "dependency": edge.dependency,
            })).collect::<Vec<_>>(),
            "cycles": self.cycles,
            "unsupported": self.unsupported,
        })
    }

    fn manifest(&mut self, ecosystem: &str, kind: &str, path: &str) {
        self.manifests.push(ManifestRecord {
            ecosystem: ecosystem.to_string(),
            kind: kind.to_string(),
            path: path.to_string(),
        });
    }

    fn package(&mut self, ecosystem: &str, name: &str, version: Option<String>, manifest: &str) {
        self.packages.push(ManifestPackage {
            ecosystem: ecosystem.to_string(),
            name: name.to_string(),
            version,
            manifest: manifest.to_string(),
        });
    }

    fn dependency(&mut self, dependency: ManifestDependency) {
        self.dependencies.push(dependency);
    }

    fn edge(&mut self, from: &str, to: &str, kind: &str) {
        self.dependency_edges.push(DependencyEdge {
            from: from.to_string(),
            to: to.to_string(),
            kind: kind.to_string(),
        });
    }

    fn local_edge(&mut self, source: &str, target: &str, dependency: &str) {
        self.local_edges.push(ProjectDependencyEdge {
            source_manifest: source.to_string(),
            target_manifest: target.to_string(),
            dependency: dependency.to_string(),
        });
    }

    fn unsupported(&mut self, manifest: &str, shape: impl Into<String>) {
        self.unsupported
            .push(format!("{manifest}: {}", shape.into()));
    }
}

fn bounded_text(path: &Path, limit: u64, what: &str) -> Result<String, ProjectError> {
    let metadata = std::fs::metadata(path)?;
    if metadata.len() > limit {
        return Err(ProjectError::Scan(format!(
            "{what} exceeds the {limit}-byte limit: {}",
            path.display()
        )));
    }
    std::fs::read_to_string(path).map_err(ProjectError::Io)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum XmlToken {
    Start {
        name: String,
        attributes: Vec<(String, String)>,
        self_closing: bool,
    },
    End {
        name: String,
    },
    Text(String),
}

const MAX_XML_DEPTH: usize = 128;

/// Bounded XML tokenizer for the small, well-formed project files (.pom,
/// .csproj, ...). It rejects unbalanced tags instead of guessing.
fn tokenize_xml(text: &str, manifest: &str) -> Result<Vec<XmlToken>, ProjectError> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut index = 0usize;
    let mut text_start = 0usize;
    while index < bytes.len() {
        if bytes[index] != b'<' {
            index += 1;
            continue;
        }
        if text_start < index {
            let chunk = text[text_start..index].trim();
            if !chunk.is_empty() {
                tokens.push(XmlToken::Text(chunk.to_string()));
            }
        }
        if text[index..].starts_with("<!--") {
            let end = text[index + 4..].find("-->").ok_or_else(|| {
                ProjectError::Scan(format!("{manifest}: unterminated XML comment"))
            })?;
            index += 4 + end + 3;
        } else if text[index..].starts_with("<![CDATA[") {
            let end = text[index + 9..].find("]]>").ok_or_else(|| {
                ProjectError::Scan(format!("{manifest}: unterminated CDATA section"))
            })?;
            tokens.push(XmlToken::Text(
                text[index + 9..index + 9 + end].trim().to_string(),
            ));
            index += 9 + end + 3;
        } else if text[index..].starts_with("<?") || text[index..].starts_with("<!") {
            let end = text[index..].find('>').ok_or_else(|| {
                ProjectError::Scan(format!("{manifest}: unterminated XML declaration"))
            })?;
            index += end + 1;
        } else {
            let end = find_tag_end(text, index)
                .ok_or_else(|| ProjectError::Scan(format!("{manifest}: unterminated XML tag")))?;
            let inner = &text[index + 1..end];
            index = end + 1;
            if let Some(name) = inner.strip_prefix('/') {
                let name = name.trim();
                match stack.pop() {
                    Some(open) if open == name => tokens.push(XmlToken::End {
                        name: name.to_string(),
                    }),
                    Some(open) => {
                        return Err(ProjectError::Scan(format!(
                            "{manifest}: closing tag `</{name}>` does not match `<{open}>`"
                        )))
                    }
                    None => {
                        return Err(ProjectError::Scan(format!(
                            "{manifest}: closing tag `</{name}>` without an open tag"
                        )))
                    }
                }
                continue;
            }
            let self_closing = inner.trim_end().ends_with('/');
            let inner = inner.trim_end().trim_end_matches('/');
            let name_end = inner.find(char::is_whitespace).unwrap_or(inner.len());
            let name = &inner[..name_end];
            if name.is_empty()
                || !name.chars().all(|character| {
                    character.is_alphanumeric() || matches!(character, '_' | '-' | '.' | ':')
                })
            {
                return Err(ProjectError::Scan(format!(
                    "{manifest}: invalid XML element name `{name}`"
                )));
            }
            let attributes = parse_xml_attributes(&inner[name_end..], manifest)?;
            tokens.push(XmlToken::Start {
                name: name.to_string(),
                attributes,
                self_closing,
            });
            if !self_closing {
                stack.push(name.to_string());
                if stack.len() > MAX_XML_DEPTH {
                    return Err(ProjectError::Scan(format!(
                        "{manifest}: XML nesting exceeds the {MAX_XML_DEPTH}-level limit"
                    )));
                }
            }
        }
        text_start = index;
    }
    if text_start < bytes.len() {
        let chunk = text[text_start..].trim();
        if !chunk.is_empty() {
            tokens.push(XmlToken::Text(chunk.to_string()));
        }
    }
    if let Some(open) = stack.pop() {
        return Err(ProjectError::Scan(format!(
            "{manifest}: unclosed XML tag `<{open}>`"
        )));
    }
    Ok(tokens)
}

fn find_tag_end(text: &str, start: usize) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (offset, character) in text[start..].char_indices() {
        match character {
            '"' | '\'' => match quote {
                Some(open) if open == character => quote = None,
                None => quote = Some(character),
                _ => {}
            },
            '>' if quote.is_none() => return Some(start + offset),
            _ => {}
        }
    }
    None
}

fn parse_xml_attributes(
    source: &str,
    manifest: &str,
) -> Result<Vec<(String, String)>, ProjectError> {
    let mut rest = source.trim();
    let mut attributes = Vec::new();
    while !rest.is_empty() {
        let Some((name, after)) = rest.split_once('=') else {
            return Err(ProjectError::Scan(format!(
                "{manifest}: malformed XML attribute `{rest}`"
            )));
        };
        let name = name.trim();
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(ProjectError::Scan(format!(
                "{manifest}: malformed XML attribute name `{name}`"
            )));
        }
        let after = after.trim_start();
        let quote = after.chars().next().filter(|c| *c == '"' || *c == '\'');
        let Some(quote) = quote else {
            return Err(ProjectError::Scan(format!(
                "{manifest}: XML attribute `{name}` has no quoted value"
            )));
        };
        let value_end = after[1..].find(quote).ok_or_else(|| {
            ProjectError::Scan(format!(
                "{manifest}: unterminated XML attribute value for `{name}`"
            ))
        })?;
        attributes.push((name.to_string(), after[1..1 + value_end].to_string()));
        rest = after[1 + value_end + 1..].trim_start();
    }
    Ok(attributes)
}

#[derive(Debug, Clone, Default)]
struct GoMod {
    module: String,
    go_version: Option<String>,
    /// (module, version, indirect)
    requires: Vec<(String, String, bool)>,
    /// (module, old version, replacement, replacement version)
    replaces: Vec<(String, Option<String>, String, Option<String>)>,
    excludes: Vec<(String, String)>,
}

fn parse_go_mod(text: &str, manifest: &str) -> Result<GoMod, ProjectError> {
    let mut result = GoMod::default();
    let mut block: Option<&str> = None;
    for (number, raw) in text.lines().enumerate() {
        let line_number = number + 1;
        let indirect = raw.contains("// indirect");
        let line = raw.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(directive) = block {
            if line == ")" {
                block = None;
                continue;
            }
            match directive {
                "require" => {
                    let fields = line.split_whitespace().collect::<Vec<_>>();
                    if fields.len() != 2 {
                        return Err(ProjectError::Scan(format!(
                            "{manifest}:{line_number}: `require` needs a module path and version"
                        )));
                    }
                    result
                        .requires
                        .push((fields[0].to_string(), fields[1].to_string(), indirect));
                }
                "replace" => parse_go_replace(line, manifest, line_number, &mut result)?,
                "exclude" => {
                    let fields = line.split_whitespace().collect::<Vec<_>>();
                    if fields.len() != 2 {
                        return Err(ProjectError::Scan(format!(
                            "{manifest}:{line_number}: `exclude` needs a module path and version"
                        )));
                    }
                    result
                        .excludes
                        .push((fields[0].to_string(), fields[1].to_string()));
                }
                _ => {}
            }
            continue;
        }
        let (directive, rest) = match line.split_once(char::is_whitespace) {
            Some((directive, rest)) => (directive, rest.trim()),
            None => (line, ""),
        };
        match directive {
            "module" => {
                if rest.is_empty() {
                    return Err(ProjectError::Scan(format!(
                        "{manifest}:{line_number}: `module` needs a module path"
                    )));
                }
                result.module = rest.to_string();
            }
            "go" => result.go_version = Some(rest.to_string()),
            "require" | "replace" | "exclude" if rest == "(" => block = Some(directive),
            "require" => {
                let fields = rest.split_whitespace().collect::<Vec<_>>();
                if fields.len() != 2 {
                    return Err(ProjectError::Scan(format!(
                        "{manifest}:{line_number}: `require` needs a module path and version"
                    )));
                }
                result
                    .requires
                    .push((fields[0].to_string(), fields[1].to_string(), indirect));
            }
            "replace" => parse_go_replace(rest, manifest, line_number, &mut result)?,
            "exclude" => {
                let fields = rest.split_whitespace().collect::<Vec<_>>();
                if fields.len() != 2 {
                    return Err(ProjectError::Scan(format!(
                        "{manifest}:{line_number}: `exclude` needs a module path and version"
                    )));
                }
                result
                    .excludes
                    .push((fields[0].to_string(), fields[1].to_string()));
            }
            "toolchain" | "godebug" | "retract" | "tool" => {}
            other => {
                return Err(ProjectError::Scan(format!(
                    "{manifest}:{line_number}: unsupported go.mod directive `{other}`"
                )))
            }
        }
    }
    if let Some(directive) = block {
        return Err(ProjectError::Scan(format!(
            "{manifest}: unclosed `{directive} (` block"
        )));
    }
    if result.module.is_empty() {
        return Err(ProjectError::Scan(format!(
            "{manifest}: go.mod has no `module` directive"
        )));
    }
    Ok(result)
}

fn parse_go_replace(
    line: &str,
    manifest: &str,
    line_number: usize,
    result: &mut GoMod,
) -> Result<(), ProjectError> {
    let Some((from, to)) = line.split_once("=>") else {
        return Err(ProjectError::Scan(format!(
            "{manifest}:{line_number}: `replace` needs `old [version] => new [version]`"
        )));
    };
    let from = from.split_whitespace().collect::<Vec<_>>();
    let to = to.split_whitespace().collect::<Vec<_>>();
    if from.is_empty() || from.len() > 2 || to.is_empty() || to.len() > 2 {
        return Err(ProjectError::Scan(format!(
            "{manifest}:{line_number}: malformed `replace` directive"
        )));
    }
    result.replaces.push((
        from[0].to_string(),
        from.get(1).map(|value| value.to_string()),
        to[0].to_string(),
        to.get(1).map(|value| value.to_string()),
    ));
    Ok(())
}

/// `use` directories of a `go.work` workspace file.
fn parse_go_work(text: &str, manifest: &str) -> Result<Vec<String>, ProjectError> {
    let mut uses = Vec::new();
    let mut block = false;
    for (number, raw) in text.lines().enumerate() {
        let line = raw.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if block {
            if line == ")" {
                block = false;
                continue;
            }
            uses.push(line.trim_matches('"').to_string());
            continue;
        }
        let (directive, rest) = match line.split_once(char::is_whitespace) {
            Some((directive, rest)) => (directive, rest.trim()),
            None => (line, ""),
        };
        match directive {
            "use" if rest == "(" => block = true,
            "use" => uses.push(rest.trim_matches('"').to_string()),
            "go" | "toolchain" | "replace" => {}
            other => {
                return Err(ProjectError::Scan(format!(
                    "{manifest}:{}: unsupported go.work directive `{other}`",
                    number + 1
                )))
            }
        }
    }
    if block {
        return Err(ProjectError::Scan(format!(
            "{manifest}: unclosed `use (` block"
        )));
    }
    Ok(uses)
}

#[derive(Debug, Clone, Default)]
struct MavenCoordinate {
    group: Option<String>,
    artifact: Option<String>,
    version: Option<String>,
    scope: Option<String>,
    optional: bool,
}

#[derive(Debug, Clone, Default)]
struct MavenProfile {
    id: String,
    active_by_default: bool,
    /// Activation kinds seen (`property`, `os`, `jdk`, `file`), for reporting.
    activations: Vec<String>,
    dependencies: Vec<MavenCoordinate>,
    managed_dependencies: Vec<MavenCoordinate>,
    properties: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default)]
struct MavenPom {
    coordinate: MavenCoordinate,
    parent: Option<MavenCoordinate>,
    /// `<parent><relativePath>`; `None` with a parent means the explicit empty
    /// element (no local parent lookup), while the Maven default is `../pom.xml`.
    parent_relative_path: Option<String>,
    modules: Vec<String>,
    dependencies: Vec<MavenCoordinate>,
    managed_dependencies: Vec<MavenCoordinate>,
    properties: BTreeMap<String, String>,
    profiles: Vec<MavenProfile>,
}

fn parse_maven_pom(text: &str, manifest: &str) -> Result<MavenPom, ProjectError> {
    let tokens = tokenize_xml(text, manifest)?;
    let mut pom = MavenPom::default();
    let mut stack: Vec<String> = Vec::new();
    let mut dependency: Option<MavenCoordinate> = None;
    let mut parent: MavenCoordinate = MavenCoordinate::default();
    let mut profile: Option<MavenProfile> = None;
    let mut saw_relative_path = false;
    for token in tokens {
        match token {
            XmlToken::Start { name, .. } => {
                if name == "dependency" {
                    dependency = Some(MavenCoordinate::default());
                }
                if name == "profile" {
                    profile = Some(MavenProfile::default());
                }
                if pom_inside(&stack, "activation")
                    && matches!(name.as_str(), "property" | "os" | "jdk" | "file")
                {
                    if let Some(profile) = profile.as_mut() {
                        profile.activations.push(name.clone());
                    }
                }
                if name == "relativePath" && pom_inside(&stack, "parent") {
                    saw_relative_path = true;
                }
                stack.push(name);
            }
            XmlToken::End { name } => {
                if name == "dependency" {
                    if let Some(coordinate) = dependency.take() {
                        if pom_inside(&stack, "profile") {
                            if let Some(profile) = profile.as_mut() {
                                if pom_inside(&stack, "dependencyManagement") {
                                    profile.managed_dependencies.push(coordinate);
                                } else {
                                    profile.dependencies.push(coordinate);
                                }
                            }
                        } else if pom_inside(&stack, "dependencyManagement") {
                            pom.managed_dependencies.push(coordinate);
                        } else {
                            pom.dependencies.push(coordinate);
                        }
                    }
                }
                if name == "profile" {
                    if let Some(mut completed) = profile.take() {
                        if completed.id.is_empty() {
                            completed.id = format!("profile-{}", pom.profiles.len() + 1);
                        }
                        pom.profiles.push(completed);
                    }
                }
                stack.pop();
            }
            XmlToken::Text(value) => {
                let value = value.trim();
                if value.is_empty() {
                    continue;
                }
                let field = stack.last().map(String::as_str).unwrap_or("");
                if let Some(coordinate) = dependency.as_mut() {
                    match field {
                        "groupId" => coordinate.group = Some(value.to_string()),
                        "artifactId" => coordinate.artifact = Some(value.to_string()),
                        "version" => coordinate.version = Some(value.to_string()),
                        "scope" => coordinate.scope = Some(value.to_string()),
                        "optional" => coordinate.optional = value == "true",
                        _ => {}
                    }
                } else if pom_inside(&stack, "parent") {
                    match field {
                        "groupId" => parent.group = Some(value.to_string()),
                        "artifactId" => parent.artifact = Some(value.to_string()),
                        "version" => parent.version = Some(value.to_string()),
                        "relativePath" => {
                            pom.parent_relative_path = Some(value.to_string());
                        }
                        _ => {}
                    }
                } else if pom_inside(&stack, "profile") {
                    let Some(profile) = profile.as_mut() else {
                        continue;
                    };
                    match field {
                        "id" => profile.id = value.to_string(),
                        "activeByDefault" => profile.active_by_default = value == "true",
                        _ => {
                            if pom_inside(&stack, "properties") {
                                profile
                                    .properties
                                    .entry(field.to_string())
                                    .or_insert_with(|| value.to_string());
                            }
                        }
                    }
                } else if field == "module" && pom_inside(&stack, "modules") {
                    pom.modules.push(value.to_string());
                } else if pom_inside(&stack, "properties") && stack.len() >= 2 {
                    pom.properties
                        .entry(field.to_string())
                        .or_insert_with(|| value.to_string());
                } else {
                    match field {
                        "groupId" => pom.coordinate.group = Some(value.to_string()),
                        "artifactId" => pom.coordinate.artifact = Some(value.to_string()),
                        "version" => pom.coordinate.version = Some(value.to_string()),
                        _ => {}
                    }
                }
            }
        }
    }
    if pom.parent.is_none() {
        pom.parent = if parent.artifact.is_some() {
            Some(parent)
        } else {
            None
        };
    }
    if pom.parent.is_some() && !saw_relative_path {
        pom.parent_relative_path = Some("../pom.xml".to_string());
    }
    Ok(pom)
}

fn pom_inside(stack: &[String], name: &str) -> bool {
    stack.iter().any(|element| element == name)
}

fn resolve_maven_property(value: &str, properties: &BTreeMap<String, String>) -> String {
    let mut resolved = value.to_string();
    for _ in 0..8 {
        let Some(start) = resolved.find("${") else {
            break;
        };
        let Some(end) = resolved[start..].find('}').map(|offset| start + offset) else {
            break;
        };
        let key = &resolved[start + 2..end];
        let Some(replacement) = properties.get(key) else {
            break;
        };
        resolved.replace_range(start..=end, replacement);
    }
    resolved
}

#[derive(Debug, Clone, Default)]
struct GradleProject {
    name: Option<String>,
    included_modules: Vec<String>,
    /// (configuration, notation, project path)
    dependencies: Vec<(String, String, Option<String>)>,
}

fn strip_block_comments(text: &str, manifest: &str) -> Result<String, ProjectError> {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("/*") {
        output.push_str(&rest[..start]);
        let Some(end) = rest[start + 2..].find("*/") else {
            return Err(ProjectError::Scan(format!(
                "{manifest}: unterminated block comment"
            )));
        };
        rest = &rest[start + 2 + end + 2..];
    }
    output.push_str(rest);
    Ok(output)
}

/// Quoted string values in a line, keeping their order.
fn quoted_values(line: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut chars = line.char_indices();
    while let Some((index, character)) = chars.next() {
        if character != '"' && character != '\'' {
            continue;
        }
        let rest = &line[index + character.len_utf8()..];
        if let Some(end) = rest.find(character) {
            values.push(rest[..end].to_string());
            for _ in 0..end {
                chars.next();
            }
            chars.next();
        }
    }
    values
}

fn parse_gradle(text: &str, manifest: &str) -> Result<GradleProject, ProjectError> {
    let text = strip_block_comments(text, manifest)?;
    let mut project = GradleProject::default();
    const CONFIGURATIONS: &[&str] = &[
        "implementation",
        "api",
        "compileOnly",
        "runtimeOnly",
        "testImplementation",
        "testCompileOnly",
        "testRuntimeOnly",
        "annotationProcessor",
        "kapt",
        "classpath",
        "developmentOnly",
    ];
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("rootProject.name") {
            if let Some(value) = quoted_values(rest).into_iter().next() {
                project.name = Some(value);
            }
            continue;
        }
        if line.starts_with("include") {
            let rest = line.trim_start_matches("include").trim_start();
            if rest.starts_with('(') || rest.starts_with('\'') || rest.starts_with('"') {
                for value in quoted_values(rest) {
                    let module = value.trim_start_matches(':').replace(':', "/");
                    if !module.is_empty() {
                        project.included_modules.push(module);
                    }
                }
            }
            continue;
        }
        for configuration in CONFIGURATIONS {
            let Some(rest) = line.strip_prefix(configuration) else {
                continue;
            };
            let rest = rest.trim_start();
            if !(rest.starts_with('(') || rest.starts_with('"') || rest.starts_with('\'')) {
                continue;
            }
            if let Some(project_path) = gradle_project_dependency(rest) {
                project.dependencies.push((
                    configuration.to_string(),
                    project_path.clone(),
                    Some(project_path),
                ));
                continue;
            }
            let values = quoted_values(rest);
            let Some(notation) = values.first() else {
                // `implementation(libs.some.alias)` and `files(...)` are not
                // coordinates; keep them visible instead of dropping them.
                project.dependencies.push((
                    configuration.to_string(),
                    rest.trim_matches(|c: char| c == '(' || c == ')' || c.is_whitespace())
                        .to_string(),
                    None,
                ));
                continue;
            };
            if notation.contains(':') {
                project
                    .dependencies
                    .push((configuration.to_string(), notation.clone(), None));
            }
        }
    }
    Ok(project)
}

fn gradle_project_dependency(source: &str) -> Option<String> {
    let start = source.find("project(")?;
    let rest = &source[start + "project(".len()..];
    quoted_values(rest)
        .into_iter()
        .next()
        .map(|value| value.trim_start_matches(':').to_string())
}

/// `gradle/libs.versions.toml` library aliases.
#[derive(Debug, Clone, Default)]
struct GradleCatalog {
    /// alias -> (group, artifact, version)
    libraries: BTreeMap<String, (String, String, Option<String>)>,
}

fn parse_gradle_catalog(text: &str, manifest: &str) -> Result<GradleCatalog, ProjectError> {
    let value = toml::from_str::<toml::Value>(text).map_err(|error| {
        ProjectError::Scan(format!(
            "invalid Gradle version catalog {manifest}: {error}"
        ))
    })?;
    let mut catalog = GradleCatalog::default();
    let versions = value.get("versions").and_then(toml::Value::as_table);
    let resolve_version = |version: Option<&toml::Value>| -> Option<String> {
        let version = version?;
        if let Some(version) = version.as_str() {
            return Some(version.to_string());
        }
        if let Some(reference) = version.get("ref").and_then(toml::Value::as_str) {
            let entry = versions?.get(reference)?;
            if let Some(version) = entry.as_str() {
                return Some(version.to_string());
            }
            for key in ["require", "strictly", "prefer"] {
                if let Some(version) = entry.get(key).and_then(toml::Value::as_str) {
                    return Some(version.to_string());
                }
            }
            return None;
        }
        None
    };
    let Some(libraries) = value.get("libraries").and_then(toml::Value::as_table) else {
        return Ok(catalog);
    };
    for (alias, entry) in libraries {
        let (group, artifact, version) = if let Some(notation) = entry.as_str() {
            let mut parts = notation.split(':');
            let group = parts.next().unwrap_or_default();
            let Some(artifact) = parts.next() else {
                return Err(ProjectError::Scan(format!(
                    "Gradle version catalog {manifest}: library `{alias}` is not a `group:artifact[:version]` coordinate"
                )));
            };
            (
                group.to_string(),
                artifact.to_string(),
                parts.next().map(str::to_string),
            )
        } else if let Some(table) = entry.as_table() {
            let (group, artifact) = match (
                table.get("group").and_then(toml::Value::as_str),
                table.get("name").and_then(toml::Value::as_str),
            ) {
                (Some(group), Some(artifact)) => (group.to_string(), artifact.to_string()),
                _ => {
                    let module = table
                        .get("module")
                        .and_then(toml::Value::as_str)
                        .unwrap_or_default();
                    let mut parts = module.split(':');
                    let group = parts.next().unwrap_or_default().to_string();
                    let Some(artifact) = parts.next() else {
                        return Err(ProjectError::Scan(format!(
                            "Gradle version catalog {manifest}: library `{alias}` has no `module` or `group`/`name`"
                        )));
                    };
                    (group, artifact.to_string())
                }
            };
            (group, artifact, resolve_version(table.get("version")))
        } else {
            return Err(ProjectError::Scan(format!(
                "Gradle version catalog {manifest}: library `{alias}` has an unsupported shape"
            )));
        };
        catalog
            .libraries
            .insert(alias.clone(), (group, artifact, version));
    }
    Ok(catalog)
}

#[derive(Debug, Clone, Default)]
struct DotnetProject {
    target_frameworks: Vec<String>,
    output_type: Option<String>,
    assembly_name: Option<String>,
    packages: Vec<(String, Option<String>)>,
    project_references: Vec<String>,
    /// Central package versions from Directory.Packages.props.
    central_versions: Vec<(String, String)>,
}

fn parse_dotnet_project(text: &str, manifest: &str) -> Result<DotnetProject, ProjectError> {
    let tokens = tokenize_xml(text, manifest)?;
    let mut project = DotnetProject::default();
    let mut stack: Vec<String> = Vec::new();
    let mut current_package: Option<(String, Option<String>)> = None;
    for token in tokens {
        match token {
            XmlToken::Start {
                name,
                attributes,
                self_closing,
            } => {
                let attribute = |key: &str| {
                    attributes
                        .iter()
                        .find(|(name, _)| name == key)
                        .map(|(_, value)| value.clone())
                };
                match name.as_str() {
                    "PackageReference" => {
                        current_package = Some((
                            attribute("Include").unwrap_or_default(),
                            attribute("Version"),
                        ));
                    }
                    "ProjectReference" => {
                        if let Some(include) = attribute("Include") {
                            project.project_references.push(include.replace('\\', "/"));
                        }
                    }
                    "PackageVersion" => {
                        if let (Some(include), Some(version)) =
                            (attribute("Include"), attribute("Version"))
                        {
                            project.central_versions.push((include, version));
                        }
                    }
                    _ => {}
                }
                if self_closing {
                    if name == "PackageReference" {
                        if let Some(package) = current_package.take() {
                            if !package.0.is_empty() {
                                project.packages.push(package);
                            }
                        }
                    }
                } else {
                    stack.push(name);
                }
            }
            XmlToken::End { name } => {
                if name == "PackageReference" {
                    if let Some(package) = current_package.take() {
                        if !package.0.is_empty() {
                            project.packages.push(package);
                        }
                    }
                }
                stack.pop();
            }
            XmlToken::Text(value) => {
                let value = value.trim();
                if value.is_empty() {
                    continue;
                }
                match stack.last().map(String::as_str) {
                    Some("Version") if current_package.is_some() => {
                        if let Some(package) = current_package.as_mut() {
                            if package.1.is_none() {
                                package.1 = Some(value.to_string());
                            }
                        }
                    }
                    Some("TargetFramework") => project.target_frameworks.push(value.to_string()),
                    Some("TargetFrameworks") => project
                        .target_frameworks
                        .extend(value.split(';').map(str::trim).map(str::to_string)),
                    Some("OutputType") => project.output_type = Some(value.to_string()),
                    Some("AssemblyName") => project.assembly_name = Some(value.to_string()),
                    _ => {}
                }
            }
        }
    }
    Ok(project)
}

fn parse_solution(text: &str, manifest: &str) -> Result<Vec<(String, String)>, ProjectError> {
    let mut projects = Vec::new();
    for (number, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if !line.starts_with("Project(") {
            continue;
        }
        let values = quoted_values(line);
        // [type guid, name, path, project guid]
        if values.len() < 3 {
            return Err(ProjectError::Scan(format!(
                "{manifest}:{}: malformed solution project entry",
                number + 1
            )));
        }
        let path = values[2].replace('\\', "/");
        if path.ends_with(".csproj")
            || path.ends_with(".fsproj")
            || path.ends_with(".vbproj")
            || path.ends_with(".vcxproj")
        {
            projects.push((values[1].clone(), path));
        }
    }
    Ok(projects)
}

#[derive(Debug, Clone, Default)]
struct SwiftPackage {
    name: Option<String>,
    /// (name, source, reference, requirement)
    dependencies: Vec<(String, String, Option<String>, Option<String>)>,
}

fn swift_call_arguments(
    text: &str,
    needle: &str,
    manifest: &str,
) -> Result<Vec<String>, ProjectError> {
    let mut results = Vec::new();
    let mut index = 0;
    while let Some(found) = text[index..].find(needle) {
        let start = index + found + needle.len();
        let mut depth = 1usize;
        let mut quote: Option<char> = None;
        let mut end = None;
        for (offset, character) in text[start..].char_indices() {
            match character {
                '"' if quote.is_none() => quote = Some('"'),
                '"' if quote == Some('"') => quote = None,
                '\'' if quote.is_none() => quote = Some('\''),
                '\'' if quote == Some('\'') => quote = None,
                '(' if quote.is_none() => depth += 1,
                ')' if quote.is_none() => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(start + offset);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = end.ok_or_else(|| {
            ProjectError::Scan(format!("{manifest}: unterminated `{needle}` call"))
        })?;
        results.push(text[start..end].to_string());
        index = end + 1;
    }
    Ok(results)
}

fn swift_key_value(arguments: &str, key: &str) -> Option<String> {
    let pattern = format!("{key}:");
    let mut index = 0;
    while let Some(found) = arguments[index..].find(&pattern) {
        let before = arguments[..index + found].trim_end();
        if before.ends_with(|character: char| character.is_alphanumeric() || character == '.') {
            index += found + pattern.len();
            continue;
        }
        let rest = arguments[index + found + pattern.len()..].trim_start();
        if let Some(value) = quoted_values(rest).into_iter().next() {
            return Some(value);
        }
        return Some(rest.trim_end_matches(',').to_string());
    }
    None
}

fn parse_swift_package(text: &str, manifest: &str) -> Result<SwiftPackage, ProjectError> {
    let mut package = SwiftPackage::default();
    for arguments in swift_call_arguments(text, ".package(", manifest)? {
        let url = swift_key_value(&arguments, "url");
        let path = swift_key_value(&arguments, "path");
        let name = swift_key_value(&arguments, "name")
            .or_else(|| url.clone())
            .or_else(|| path.clone())
            .unwrap_or_else(|| "unknown-swift-package".to_string());
        let requirement = ["from", "exact", "branch", "revision", "range"]
            .iter()
            .find_map(|key| swift_key_value(&arguments, key).map(|value| format!("{key}: {value}")))
            .or_else(|| {
                arguments
                    .find(".upToNextMajor")
                    .map(|_| "upToNextMajor".to_string())
            });
        let source = if path.is_some() {
            "path"
        } else if url.as_deref().is_some_and(|url| url.starts_with("http")) {
            "url"
        } else {
            "registry"
        };
        package
            .dependencies
            .push((name, source.to_string(), path.clone().or(url), requirement));
    }
    if let Some(arguments) = swift_call_arguments(text, "Package(", manifest)?
        .into_iter()
        .next()
    {
        package.name = swift_key_value(&arguments, "name");
    }
    Ok(package)
}

fn cmake_commands(text: &str, manifest: &str) -> Result<Vec<(String, Vec<String>)>, ProjectError> {
    let mut cleaned = String::with_capacity(text.len());
    for line in text.lines() {
        let mut in_quote = false;
        for (index, character) in line.char_indices() {
            if character == '"' {
                in_quote = !in_quote;
            }
            if character == '#' && !in_quote {
                cleaned.push_str(&line[..index]);
                cleaned.push('\n');
                break;
            }
            if index == line.len() - character.len_utf8() {
                cleaned.push_str(line);
                cleaned.push('\n');
            }
        }
        if line.is_empty() {
            cleaned.push('\n');
        }
    }
    let mut commands = Vec::new();
    let mut index = 0;
    while let Some(open) = cleaned[index..].find('(') {
        let absolute = index + open;
        let mut name_start = absolute;
        while name_start > 0 {
            let character = cleaned[..name_start].chars().next_back().unwrap();
            if character.is_alphanumeric() || character == '_' {
                name_start -= character.len_utf8();
            } else {
                break;
            }
        }
        let name = cleaned[name_start..absolute].trim().to_ascii_lowercase();
        let (arguments, end) = balanced_arguments(&cleaned, absolute, manifest)?;
        if !name.is_empty() {
            commands.push((name, split_command_arguments(&arguments)));
        }
        index = end + 1;
    }
    Ok(commands)
}

fn balanced_arguments(
    text: &str,
    open: usize,
    manifest: &str,
) -> Result<(String, usize), ProjectError> {
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    for (offset, character) in text[open..].char_indices() {
        match character {
            '"' | '\'' => match quote {
                Some(open_quote) if open_quote == character => quote = None,
                None => quote = Some(character),
                _ => {}
            },
            '(' if quote.is_none() => depth += 1,
            ')' if quote.is_none() => {
                depth -= 1;
                if depth == 0 {
                    return Ok((text[open + 1..open + offset].to_string(), open + offset));
                }
            }
            _ => {}
        }
    }
    Err(ProjectError::Scan(format!(
        "{manifest}: unterminated command arguments"
    )))
}

fn split_command_arguments(arguments: &str) -> Vec<String> {
    let mut values = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for character in arguments.chars() {
        match character {
            '"' | '\'' => match quote {
                Some(open) if open == character => quote = None,
                None => quote = Some(character),
                _ => current.push(character),
            },
            character if (character.is_whitespace() || character == ',') && quote.is_none() => {
                if !current.is_empty() {
                    values.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(character),
        }
    }
    if !current.is_empty() {
        values.push(current);
    }
    values
}

#[derive(Debug, Clone, Default)]
struct Pubspec {
    name: Option<String>,
    version: Option<String>,
    sdk_constraint: Option<String>,
    flutter: bool,
    dependencies: Vec<ManifestDependency>,
}

fn parse_pubspec(text: &str, manifest: &str) -> Result<Pubspec, ProjectError> {
    let mut pubspec = Pubspec::default();
    let mut section = String::new();
    let mut current: Option<ManifestDependency> = None;
    let push_current = |current: &mut Option<ManifestDependency>, pubspec: &mut Pubspec| {
        if let Some(dependency) = current.take() {
            pubspec.dependencies.push(dependency);
        }
    };
    for (number, raw) in text.lines().enumerate() {
        if raw.trim().is_empty() || raw.trim_start().starts_with('#') {
            continue;
        }
        if raw.contains('\t') {
            return Err(ProjectError::Scan(format!(
                "{manifest}:{}: YAML indentation must use spaces, not tabs",
                number + 1
            )));
        }
        let indent = raw.len() - raw.trim_start().len();
        let line = raw.trim();
        let Some((key, value)) = line.split_once(':') else {
            return Err(ProjectError::Scan(format!(
                "{manifest}:{}: expected `key: value`",
                number + 1
            )));
        };
        let key = key.trim();
        let value = unquote(value.trim());
        if indent == 0 {
            push_current(&mut current, &mut pubspec);
            section = key.to_string();
            match key {
                "name" => pubspec.name = Some(value),
                "version" => pubspec.version = Some(value),
                "flutter" => pubspec.flutter = true,
                _ => {}
            }
        } else if indent == 2 {
            if section == "environment" {
                if key == "sdk" {
                    pubspec.sdk_constraint = Some(value);
                }
                continue;
            }
            if matches!(
                section.as_str(),
                "dependencies" | "dev_dependencies" | "dependency_overrides"
            ) {
                push_current(&mut current, &mut pubspec);
                let mut dependency = ManifestDependency::new("dart", key);
                if section == "dev_dependencies" {
                    dependency.dependency_kind = "dev".to_string();
                }
                if section == "dependency_overrides" {
                    dependency.dependency_kind = "optional".to_string();
                }
                if !value.is_empty() {
                    dependency.requirement = Some(value.clone());
                }
                if value == "flutter" {
                    dependency.source = "sdk".to_string();
                }
                current = Some(dependency);
            }
        } else if let Some(dependency) = current.as_mut() {
            match key {
                "path" => {
                    dependency.source = "path".to_string();
                    dependency.path = Some(value);
                }
                "git" => dependency.source = "git".to_string(),
                "url" => dependency.path = Some(value),
                "version" => dependency.requirement = Some(value),
                "sdk" => {
                    dependency.source = "sdk".to_string();
                    dependency.requirement = Some(format!("sdk: {value}"));
                }
                _ => {}
            }
        }
    }
    push_current(&mut current, &mut pubspec);
    Ok(pubspec)
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    if (value.starts_with('"') && value.ends_with('"') && value.len() >= 2)
        || (value.starts_with('\'') && value.ends_with('\'') && value.len() >= 2)
    {
        value[1..value.len() - 1].to_string()
    } else {
        value.to_string()
    }
}

const MAX_INVENTORY_DEPENDENCIES: usize = 200_000;
const MAX_REQUIREMENTS_INCLUDE_DEPTH: usize = 8;
const MAX_CYCLE_SEARCH_DEPTH: usize = 256;

fn identity(ecosystem: &str, name: &str, version: Option<&str>) -> String {
    match version {
        Some(version) => format!("{ecosystem}:{name}@{version}"),
        None => format!("{ecosystem}:{name}"),
    }
}

fn pinned_python_version(specification: &str) -> Option<String> {
    for part in specification.split(',') {
        let part = part.trim();
        if let Some(version) = part.strip_prefix("===") {
            return Some(version.trim().to_string());
        }
        if let Some(version) = part.strip_prefix("==") {
            let version = version.trim();
            if !version.contains('*') {
                return Some(version.to_string());
            }
        }
    }
    None
}

/// Parse one PEP 508 style requirement line into a dependency record.
fn python_requirement(line: &str) -> Result<Option<ManifestDependency>, String> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    let (body, marker) = match line.split_once(';') {
        Some((body, marker)) => (body.trim(), Some(marker.trim())),
        None => (line, None),
    };
    let mut body = body;
    // Hashes may follow the requirement: `pkg==1.0 --hash=sha256:...`
    let mut checksum = None;
    let mut kept = Vec::new();
    for token in body.split_whitespace() {
        if let Some(hash) = token.strip_prefix("--hash=") {
            checksum = Some(hash.to_string());
        } else {
            kept.push(token);
        }
    }
    let joined = kept.join(" ");
    body = &joined;
    let name_end = body
        .find(|character: char| {
            !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
        })
        .unwrap_or(body.len());
    let name = &body[..name_end];
    if name.is_empty()
        || !name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        return Err(format!("invalid Python requirement `{line}`"));
    }
    let mut dependency = ManifestDependency::new("python", name);
    dependency.checksum = checksum;
    dependency.environment = marker.map(str::to_string);
    let mut rest = body[name_end..].trim();
    if rest.starts_with('[') {
        let end = rest
            .find(']')
            .ok_or_else(|| format!("unterminated extras in `{line}`"))?;
        rest = rest[end + 1..].trim();
    }
    if let Some(reference) = rest.strip_prefix('@') {
        let reference = reference.trim();
        dependency.source = if reference.starts_with("git+") {
            "git".to_string()
        } else {
            "url".to_string()
        };
        dependency.path = Some(reference.to_string());
        dependency.requirement = Some(format!("@ {reference}"));
        return Ok(Some(dependency));
    }
    if rest.starts_with("git+") || rest.starts_with("http://") || rest.starts_with("https://") {
        dependency.source = if rest.starts_with("git+") {
            "git".to_string()
        } else {
            "url".to_string()
        };
        dependency.path = Some(rest.to_string());
        return Ok(Some(dependency));
    }
    if !rest.is_empty() {
        dependency.requirement = Some(rest.to_string());
        dependency.resolved_version = pinned_python_version(rest);
    }
    Ok(Some(dependency))
}

fn inventory_requirements_file(
    root: &Path,
    file: &Path,
    relative: &str,
    inventory: &mut ManifestInventory,
    depth: usize,
    visited: &mut BTreeSet<PathBuf>,
) -> Result<(), ProjectError> {
    if depth > MAX_REQUIREMENTS_INCLUDE_DEPTH {
        return Err(ProjectError::Scan(format!(
            "{relative}: requirements includes exceed the {MAX_REQUIREMENTS_INCLUDE_DEPTH}-level limit"
        )));
    }
    let canonical = file.canonicalize().map_err(ProjectError::Io)?;
    if !canonical.starts_with(root) {
        return Err(ProjectError::UnsafePath);
    }
    if !visited.insert(canonical.clone()) {
        return Err(ProjectError::Scan(format!(
            "{relative}: requirements include cycle"
        )));
    }
    let text = bounded_text(file, MAX_PACKAGE_MANIFEST_BYTES, "requirements file")?;
    inventory.manifest("python", "requirements", relative);
    // Join continuation lines so hashes stay attached to their requirement.
    let mut logical = String::new();
    let mut lines = Vec::new();
    for raw in text.lines() {
        if let Some(prefix) = raw.strip_suffix('\\') {
            logical.push_str(prefix);
            logical.push(' ');
        } else {
            logical.push_str(raw);
            lines.push(std::mem::take(&mut logical));
        }
    }
    if !logical.trim().is_empty() {
        lines.push(logical);
    }
    for line in lines {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let without_comment = match line.split_once(" #") {
            Some((before, _)) => before.trim(),
            None => line,
        };
        let mut hash = None;
        let mut requirement = Vec::new();
        for token in without_comment.split_whitespace() {
            if let Some(value) = token.strip_prefix("--hash=") {
                hash = Some(value.to_string());
            } else {
                requirement.push(token);
            }
        }
        let requirement = requirement.join(" ");
        if let Some(include) = requirement
            .strip_prefix("-r ")
            .or_else(|| requirement.strip_prefix("--requirement "))
            .or_else(|| requirement.strip_prefix("-c "))
            .or_else(|| requirement.strip_prefix("--constraint "))
        {
            let target = file
                .parent()
                .unwrap_or_else(|| Path::new(""))
                .join(include.trim());
            let target_relative = target
                .strip_prefix(root)
                .unwrap_or(&target)
                .to_string_lossy()
                .replace('\\', "/");
            inventory_requirements_file(
                root,
                &target,
                &target_relative,
                inventory,
                depth + 1,
                visited,
            )?;
            continue;
        }
        if let Some(editable) = requirement.strip_prefix("-e ") {
            let path = editable.trim();
            let mut dependency = ManifestDependency::new("python", path);
            dependency.source = "path".to_string();
            dependency.path = Some(path.to_string());
            dependency.dependency_kind = "dev".to_string();
            inventory.dependency(dependency);
            continue;
        }
        if requirement.starts_with('-') {
            // Index options and flags do not name a dependency.
            continue;
        }
        let mut dependency = python_requirement(&requirement)
            .map_err(|message| ProjectError::Scan(format!("{relative}: {message}")))?;
        if let Some(dependency) = dependency.as_mut() {
            if dependency.checksum.is_none() {
                dependency.checksum = hash;
            }
            inventory.dependency(dependency.clone());
        }
    }
    visited.remove(&canonical);
    Ok(())
}

fn inventory_python_project(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let value = toml::from_str::<toml::Value>(text).map_err(|error| {
        ProjectError::Scan(format!(
            "invalid Python project manifest {manifest}: {error}"
        ))
    })?;
    inventory.manifest("python", "package", manifest);
    if let Some(project) = value.get("project") {
        if let Some(name) = project.get("name").and_then(toml::Value::as_str) {
            inventory.package(
                "python",
                name,
                project
                    .get("version")
                    .and_then(toml::Value::as_str)
                    .map(str::to_string),
                manifest,
            );
        }
        if let Some(items) = project.get("dependencies").and_then(toml::Value::as_array) {
            for requirement in items.iter().filter_map(toml::Value::as_str) {
                if let Some(dependency) = python_requirement(requirement)
                    .map_err(|message| ProjectError::Scan(format!("{manifest}: {message}")))?
                {
                    inventory.dependency(dependency);
                }
            }
        }
        if let Some(optional) = project
            .get("optional-dependencies")
            .and_then(toml::Value::as_table)
        {
            for (group, requirements) in optional {
                for requirement in requirements
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(toml::Value::as_str)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
                {
                    if let Some(mut dependency) = python_requirement(requirement)
                        .map_err(|message| ProjectError::Scan(format!("{manifest}: {message}")))?
                    {
                        dependency.dependency_kind = "optional".to_string();
                        dependency.environment = Some(format!("extra: {group}"));
                        inventory.dependency(dependency);
                    }
                }
            }
        }
    }
    if let Some(groups) = value
        .get("dependency-groups")
        .and_then(toml::Value::as_table)
    {
        for (group, items) in groups {
            for requirement in items
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(toml::Value::as_str)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
            {
                if let Some(mut dependency) = python_requirement(requirement)
                    .map_err(|message| ProjectError::Scan(format!("{manifest}: {message}")))?
                {
                    dependency.dependency_kind = if group == "main" {
                        "runtime".to_string()
                    } else {
                        "dev".to_string()
                    };
                    inventory.dependency(dependency);
                }
            }
        }
    }
    if let Some(poetry) = value.get("tool").and_then(|tool| tool.get("poetry")) {
        if let Some(name) = poetry.get("name").and_then(toml::Value::as_str) {
            inventory.package(
                "python",
                name,
                poetry
                    .get("version")
                    .and_then(toml::Value::as_str)
                    .map(str::to_string),
                manifest,
            );
        }
        fn poetry_dependencies(
            section: Option<&toml::Value>,
            kind: &str,
            inventory: &mut ManifestInventory,
            manifest: &str,
        ) -> Result<(), ProjectError> {
            let Some(dependencies) = section.and_then(toml::Value::as_table) else {
                return Ok(());
            };
            for (alias, specification) in dependencies {
                if alias == "python" {
                    continue;
                }
                let name = specification
                    .get("package")
                    .and_then(toml::Value::as_str)
                    .unwrap_or(alias);
                let mut dependency = ManifestDependency::new("python", name);
                dependency.dependency_kind = kind.to_string();
                if let Some(version) = specification.get("version").and_then(toml::Value::as_str) {
                    dependency.requirement = Some(version.to_string());
                    dependency.resolved_version = pinned_python_version(version);
                }
                if let Some(path) = specification.get("path").and_then(toml::Value::as_str) {
                    dependency.source = "path".to_string();
                    dependency.path = Some(path.to_string());
                    if let Some(target) =
                        resolve_relative_manifest_path(manifest, path, "pyproject.toml")
                    {
                        inventory.local_edge(manifest, &target, name);
                    }
                }
                if let Some(git) = specification.get("git").and_then(toml::Value::as_str) {
                    dependency.source = "git".to_string();
                    dependency.path = Some(git.to_string());
                }
                if specification.get("optional").and_then(toml::Value::as_bool) == Some(true) {
                    dependency.dependency_kind = "optional".to_string();
                }
                inventory.dependency(dependency);
            }
            Ok(())
        }
        poetry_dependencies(poetry.get("dependencies"), "runtime", inventory, manifest)?;
        poetry_dependencies(poetry.get("dev-dependencies"), "dev", inventory, manifest)?;
        if let Some(groups) = poetry.get("group").and_then(toml::Value::as_table) {
            for group in groups.values() {
                poetry_dependencies(group.get("dependencies"), "dev", inventory, manifest)?;
            }
        }
    }
    Ok(())
}

fn inventory_python_lock(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
    poetry: bool,
) -> Result<(), ProjectError> {
    let value = toml::from_str::<toml::Value>(text).map_err(|error| {
        ProjectError::Scan(format!("invalid Python lockfile {manifest}: {error}"))
    })?;
    inventory.manifest("python", "lockfile", manifest);
    let mut hashes = BTreeMap::<String, String>::new();
    if poetry {
        if let Some(files) = value
            .get("metadata")
            .and_then(|metadata| metadata.get("files"))
            .and_then(toml::Value::as_table)
        {
            for (name, entries) in files {
                if let Some(hash) = entries
                    .as_array()
                    .and_then(|entries| entries.iter().find_map(|entry| entry.get("hash")))
                    .and_then(toml::Value::as_str)
                {
                    hashes.insert(name.clone(), hash.to_string());
                }
            }
        }
    }
    let mut count = 0usize;
    for package in value
        .get("package")
        .and_then(toml::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        count += 1;
        if count > MAX_INVENTORY_DEPENDENCIES {
            return Err(ProjectError::Scan(format!(
                "{manifest}: dependency inventory exceeds the {MAX_INVENTORY_DEPENDENCIES}-entry limit"
            )));
        }
        let Some(name) = package.get("name").and_then(toml::Value::as_str) else {
            continue;
        };
        let version = package.get("version").and_then(toml::Value::as_str);
        let mut dependency = ManifestDependency::new("python", name);
        dependency.source = "lockfile".to_string();
        dependency.dependency_kind =
            if package.get("optional").and_then(toml::Value::as_bool) == Some(true) {
                "optional".to_string()
            } else if poetry {
                match package.get("category").and_then(toml::Value::as_str) {
                    Some("dev") => "dev".to_string(),
                    _ => "indirect".to_string(),
                }
            } else {
                "indirect".to_string()
            };
        dependency.resolved_version = version.map(str::to_string);
        dependency.checksum = hashes.get(name).cloned().or_else(|| {
            package
                .get("sdist")
                .and_then(|sdist| sdist.get("hash"))
                .and_then(toml::Value::as_str)
                .map(str::to_string)
        });
        if package.get("yanked").and_then(toml::Value::as_bool) == Some(true) {
            dependency.advisory = Some(
                package
                    .get("yank_reason")
                    .and_then(toml::Value::as_str)
                    .map(|reason| format!("yanked: {reason}"))
                    .unwrap_or_else(|| "yanked".to_string()),
            );
        }
        if let Some(license) = package.get("license").and_then(toml::Value::as_str) {
            dependency.license = Some(license.to_string());
        }
        if let Some(source) = package.get("source").and_then(toml::Value::as_table) {
            if source
                .get("editable")
                .and_then(toml::Value::as_str)
                .is_some()
                || source
                    .get("directory")
                    .and_then(toml::Value::as_str)
                    .is_some()
            {
                dependency.source = "path".to_string();
                dependency.path = source
                    .get("editable")
                    .or_else(|| source.get("directory"))
                    .and_then(toml::Value::as_str)
                    .map(str::to_string);
            } else if source.get("git").and_then(toml::Value::as_str).is_some() {
                dependency.source = "git".to_string();
            }
        }
        let from = identity("python", name, version);
        if let Some(dependencies) = package.get("dependencies").and_then(toml::Value::as_array) {
            for entry in dependencies {
                let target = match entry {
                    toml::Value::String(name) => name
                        .split(|character: char| {
                            character.is_whitespace() || "<>=!~;[(".contains(character)
                        })
                        .next()
                        .unwrap_or(name)
                        .to_string(),
                    toml::Value::Table(table) => table
                        .get("name")
                        .and_then(toml::Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    _ => continue,
                };
                if !target.is_empty() {
                    inventory.edge(&from, &format!("python:{target}"), "resolved");
                }
            }
        }
        inventory.dependency(dependency);
    }
    Ok(())
}

fn inventory_cargo_manifest(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let value = toml::from_str::<toml::Value>(text).map_err(|error| {
        ProjectError::Scan(format!("invalid Cargo manifest {manifest}: {error}"))
    })?;
    if let Some(package) = value.get("package") {
        if let Some(name) = package.get("name").and_then(toml::Value::as_str) {
            inventory.package(
                "cargo",
                name,
                package
                    .get("version")
                    .and_then(toml::Value::as_str)
                    .map(str::to_string),
                manifest,
            );
        }
    }
    inventory.manifest(
        "cargo",
        if value.get("workspace").is_some() {
            "workspace"
        } else {
            "package"
        },
        manifest,
    );
    fn collect(
        section: Option<&toml::Value>,
        kind: &str,
        target: Option<&str>,
        inventory: &mut ManifestInventory,
        manifest: &str,
    ) {
        let Some(table) = section.and_then(toml::Value::as_table) else {
            return;
        };
        for (name, specification) in table {
            let mut dependency = ManifestDependency::new("cargo", name);
            dependency.dependency_kind = kind.to_string();
            dependency.environment = target.map(|target| format!("target: {target}"));
            match specification {
                toml::Value::String(version) => dependency.requirement = Some(version.clone()),
                toml::Value::Table(table) => {
                    if let Some(version) = table.get("version").and_then(toml::Value::as_str) {
                        dependency.requirement = Some(version.to_string());
                    }
                    if table.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
                        dependency.source = "workspace".to_string();
                    }
                    if let Some(path) = table.get("path").and_then(toml::Value::as_str) {
                        dependency.source = "path".to_string();
                        dependency.path = Some(path.to_string());
                        if let Some(target) =
                            resolve_relative_manifest_path(manifest, path, "Cargo.toml")
                        {
                            inventory.local_edge(manifest, &target, name);
                        }
                    }
                    if let Some(git) = table.get("git").and_then(toml::Value::as_str) {
                        dependency.source = "git".to_string();
                        dependency.path = Some(git.to_string());
                    }
                    if table.get("optional").and_then(toml::Value::as_bool) == Some(true) {
                        dependency.dependency_kind = "optional".to_string();
                    }
                }
                _ => {}
            }
            inventory.dependency(dependency);
        }
    }
    collect(
        value.get("dependencies"),
        "runtime",
        None,
        inventory,
        manifest,
    );
    collect(
        value.get("dev-dependencies"),
        "dev",
        None,
        inventory,
        manifest,
    );
    collect(
        value.get("build-dependencies"),
        "build",
        None,
        inventory,
        manifest,
    );
    if let Some(workspace) = value.get("workspace") {
        collect(
            workspace.get("dependencies"),
            "runtime",
            None,
            inventory,
            manifest,
        );
    }
    if let Some(targets) = value.get("target").and_then(toml::Value::as_table) {
        for (target, table) in targets {
            collect(
                table.get("dependencies"),
                "runtime",
                Some(target),
                inventory,
                manifest,
            );
            collect(
                table.get("dev-dependencies"),
                "dev",
                Some(target),
                inventory,
                manifest,
            );
            collect(
                table.get("build-dependencies"),
                "build",
                Some(target),
                inventory,
                manifest,
            );
        }
    }
    Ok(())
}

fn inventory_cargo_lock(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let value = toml::from_str::<toml::Value>(text).map_err(|error| {
        ProjectError::Scan(format!("invalid Cargo lockfile {manifest}: {error}"))
    })?;
    inventory.manifest("cargo", "lockfile", manifest);
    let mut count = 0usize;
    for package in value
        .get("package")
        .and_then(toml::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        count += 1;
        if count > MAX_INVENTORY_DEPENDENCIES {
            return Err(ProjectError::Scan(format!(
                "{manifest}: dependency inventory exceeds the {MAX_INVENTORY_DEPENDENCIES}-entry limit"
            )));
        }
        let Some(name) = package.get("name").and_then(toml::Value::as_str) else {
            continue;
        };
        let version = package.get("version").and_then(toml::Value::as_str);
        let mut dependency = ManifestDependency::new("cargo", name);
        dependency.source = "lockfile".to_string();
        dependency.dependency_kind = "indirect".to_string();
        dependency.resolved_version = version.map(str::to_string);
        dependency.checksum = package
            .get("checksum")
            .and_then(toml::Value::as_str)
            .map(str::to_string);
        let from = identity("cargo", name, version);
        if let Some(dependencies) = package.get("dependencies").and_then(toml::Value::as_array) {
            for entry in dependencies.iter().filter_map(toml::Value::as_str) {
                let mut fields = entry.split_whitespace();
                let dependency_name = fields.next().unwrap_or(entry);
                let dependency_version = fields.next().filter(|field| {
                    field.starts_with(|character: char| character.is_ascii_digit())
                });
                inventory.edge(
                    &from,
                    &identity("cargo", dependency_name, dependency_version),
                    "resolved",
                );
            }
        }
        inventory.dependency(dependency);
    }
    Ok(())
}

fn inventory_npm_manifest(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let value = serde_json::from_str::<serde_json::Value>(text).map_err(|error| {
        ProjectError::Scan(format!("invalid package manifest {manifest}: {error}"))
    })?;
    let name = value.get("name").and_then(serde_json::Value::as_str);
    let version = value.get("version").and_then(serde_json::Value::as_str);
    if let Some(name) = name {
        inventory.package("npm", name, version.map(str::to_string), manifest);
    }
    inventory.manifest(
        "npm",
        if value.get("workspaces").is_some() {
            "workspace"
        } else {
            "package"
        },
        manifest,
    );
    let from = name
        .map(|name| identity("npm", name, version))
        .unwrap_or_else(|| format!("manifest:{manifest}"));
    for (section, kind) in [
        ("dependencies", "runtime"),
        ("devDependencies", "dev"),
        ("optionalDependencies", "optional"),
        ("peerDependencies", "peer"),
    ] {
        let Some(table) = value.get(section).and_then(serde_json::Value::as_object) else {
            continue;
        };
        for (dependency_name, specification) in table {
            let mut dependency = ManifestDependency::new("npm", dependency_name);
            dependency.dependency_kind = kind.to_string();
            if let Some(specification) = specification.as_str() {
                dependency.requirement = Some(specification.to_string());
                if let Some(version) = specification.strip_prefix("workspace:") {
                    dependency.source = "workspace".to_string();
                    dependency.requirement = Some(version.to_string());
                }
                if let Some(path) = specification
                    .strip_prefix("file:")
                    .or_else(|| specification.strip_prefix("link:"))
                    .or_else(|| specification.strip_prefix("portal:"))
                {
                    dependency.source = "path".to_string();
                    dependency.path = Some(path.to_string());
                    if let Some(target) =
                        resolve_relative_manifest_path(manifest, path, "package.json")
                    {
                        inventory.local_edge(manifest, &target, dependency_name);
                    }
                }
                if specification.starts_with("git")
                    || specification.starts_with("github:")
                    || specification.contains("github.com")
                {
                    dependency.source = "git".to_string();
                    dependency.path = Some(specification.to_string());
                }
            }
            inventory.edge(&from, &format!("npm:{dependency_name}"), "declared");
            inventory.dependency(dependency);
        }
    }
    Ok(())
}

fn inventory_npm_lock(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let value = serde_json::from_str::<serde_json::Value>(text)
        .map_err(|error| ProjectError::Scan(format!("invalid npm lockfile {manifest}: {error}")))?;
    inventory.manifest("npm", "lockfile", manifest);
    let Some(packages) = value.get("packages").and_then(serde_json::Value::as_object) else {
        if value.get("dependencies").is_some() {
            inventory.unsupported(
                manifest,
                "npm v1 lockfile tree resolution is not modeled; only `packages` entries are read",
            );
        }
        return Ok(());
    };
    let mut count = 0usize;
    for (path, entry) in packages {
        if path.is_empty() {
            continue;
        }
        count += 1;
        if count > MAX_INVENTORY_DEPENDENCIES {
            return Err(ProjectError::Scan(format!(
                "{manifest}: dependency inventory exceeds the {MAX_INVENTORY_DEPENDENCIES}-entry limit"
            )));
        }
        let name = entry
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .or_else(|| path.rsplit("node_modules/").next().map(str::to_string));
        let Some(name) = name else {
            continue;
        };
        let version = entry.get("version").and_then(serde_json::Value::as_str);
        let mut dependency = ManifestDependency::new("npm", &name);
        dependency.source = "lockfile".to_string();
        dependency.resolved_version = version.map(str::to_string);
        dependency.checksum = entry
            .get("integrity")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        dependency.license = entry
            .get("license")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        if let Some(deprecated) = entry
            .get("deprecated")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
        {
            dependency.advisory = Some(format!("deprecated: {deprecated}"));
        }
        dependency.dependency_kind =
            if entry.get("dev").and_then(serde_json::Value::as_bool) == Some(true) {
                "dev".to_string()
            } else if entry.get("optional").and_then(serde_json::Value::as_bool) == Some(true) {
                "optional".to_string()
            } else {
                "indirect".to_string()
            };
        if entry.get("link").and_then(serde_json::Value::as_bool) == Some(true) {
            dependency.source = "path".to_string();
            dependency.path = entry
                .get("resolved")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
        }
        let from = identity("npm", &name, version);
        for section in ["dependencies", "optionalDependencies", "peerDependencies"] {
            if let Some(children) = entry.get(section).and_then(serde_json::Value::as_object) {
                for child in children.keys() {
                    inventory.edge(&from, &format!("npm:{child}"), "resolved");
                }
            }
        }
        inventory.dependency(dependency);
    }
    Ok(())
}

fn inventory_go(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
    go_checksums: &BTreeMap<String, String>,
) -> Result<(), ProjectError> {
    let parsed = parse_go_mod(text, manifest)?;
    inventory.manifest("go", "module", manifest);
    inventory.package("go", &parsed.module, None, manifest);
    for (name, version, indirect) in &parsed.requires {
        let mut dependency = ManifestDependency::new("go", name);
        dependency.requirement = Some(version.clone());
        dependency.resolved_version = Some(version.clone());
        dependency.dependency_kind = if *indirect {
            "indirect".to_string()
        } else {
            "runtime".to_string()
        };
        dependency.checksum = go_checksums.get(&format!("{name}@{version}")).cloned();
        inventory.edge(
            &format!("go:{}", parsed.module),
            &identity("go", name, Some(version)),
            "declared",
        );
        inventory.dependency(dependency);
    }
    for (old, old_version, new, new_version) in &parsed.replaces {
        let local = resolve_relative_manifest_path(manifest, new, "go.mod");
        if let Some(target) = &local {
            inventory.local_edge(manifest, target, old);
            inventory.unsupported(
                manifest,
                format!("`replace {old} => {new}` points at a local module; its dependencies are not merged"),
            );
        }
        let old_identity = match old_version {
            Some(version) => format!("{old}@{version}"),
            None => old.clone(),
        };
        for dependency in &mut inventory.dependencies {
            if dependency.ecosystem != "go" || dependency.name != *old {
                continue;
            }
            if local.is_none() {
                dependency.resolved_version = new_version.clone();
                dependency.source = "module".to_string();
                dependency.path = Some(new.clone());
            }
            let _ = &old_identity;
        }
    }
    for (name, version) in &parsed.excludes {
        inventory.unsupported(
            manifest,
            format!("excluded module {name}@{version} is not modeled"),
        );
    }
    Ok(())
}

fn inventory_go_sum(go_checksums: &mut BTreeMap<String, String>, text: &str) {
    for line in text.lines() {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.len() != 3 {
            continue;
        }
        let (name, version, hash) = (fields[0], fields[1], fields[2]);
        if version.ends_with("/go.mod") {
            continue;
        }
        go_checksums.insert(format!("{name}@{version}"), hash.to_string());
    }
}

/// Join a manifest-relative base directory with a relative path, dropping
/// `.` and resolving `..` lexically (paths stay project-relative).
fn normalize_manifest_path(base_directory: &str, relative: &str) -> String {
    let mut segments: Vec<String> = base_directory
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .map(str::to_string)
        .collect();
    for segment in relative.replace('\\', "/").split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if segments.pop().is_none() {
                    // Keep the escape visible so the result cannot alias a
                    // real project-relative manifest path.
                    segments.push("..".to_string());
                }
            }
            other => segments.push(other.to_string()),
        }
    }
    segments.join("/")
}

fn pom_coordinate(pom: &MavenPom) -> (Option<String>, Option<String>) {
    (
        pom.coordinate
            .group
            .clone()
            .or_else(|| pom.parent.as_ref().and_then(|parent| parent.group.clone())),
        pom.coordinate.artifact.clone(),
    )
}

fn maven_parent_path(
    path: &str,
    pom: &MavenPom,
    poms: &BTreeMap<String, MavenPom>,
    by_coordinate: &BTreeMap<(String, String), String>,
) -> Option<String> {
    if let Some(relative) = &pom.parent_relative_path {
        let base = path.rsplit_once('/').map(|(base, _)| base).unwrap_or("");
        let candidate = normalize_manifest_path(base, relative);
        if let Some(candidate_pom) = poms.get(&candidate) {
            // Maven only accepts a relative parent when the coordinates match;
            // otherwise it falls back to the repository, which is not readable
            // offline.
            let matches = match &pom.parent {
                Some(parent) => {
                    let (group, artifact) = pom_coordinate(candidate_pom);
                    parent
                        .group
                        .as_ref()
                        .is_none_or(|expected| group.as_ref() == Some(expected))
                        && parent
                            .artifact
                            .as_ref()
                            .is_none_or(|expected| artifact.as_ref() == Some(expected))
                }
                None => true,
            };
            if matches {
                return Some(candidate);
            }
        }
    }
    let parent = pom.parent.as_ref()?;
    let group = parent.group.as_ref()?;
    let artifact = parent.artifact.as_ref()?;
    by_coordinate
        .get(&(group.clone(), artifact.clone()))
        .cloned()
}

fn maven_effective_properties(
    path: &str,
    poms: &BTreeMap<String, MavenPom>,
    by_coordinate: &BTreeMap<(String, String), String>,
    visiting: &mut Vec<String>,
) -> BTreeMap<String, String> {
    if visiting.iter().any(|entry| entry == path) || visiting.len() > 64 {
        return BTreeMap::new();
    }
    visiting.push(path.to_string());
    let pom = &poms[path];
    let mut properties = match maven_parent_path(path, pom, poms, by_coordinate) {
        Some(parent) => maven_effective_properties(&parent, poms, by_coordinate, visiting),
        None => BTreeMap::new(),
    };
    visiting.pop();
    for (key, value) in &pom.properties {
        properties.insert(key.clone(), value.clone());
    }
    for profile in pom
        .profiles
        .iter()
        .filter(|profile| profile.active_by_default)
    {
        for (key, value) in &profile.properties {
            properties.insert(key.clone(), value.clone());
        }
    }
    let group = pom
        .coordinate
        .group
        .clone()
        .or_else(|| pom.parent.as_ref().and_then(|parent| parent.group.clone()));
    let version = pom.coordinate.version.clone().or_else(|| {
        pom.parent
            .as_ref()
            .and_then(|parent| parent.version.clone())
    });
    if let Some(group) = group {
        properties.insert("project.groupId".to_string(), group.clone());
        properties.insert("pom.groupId".to_string(), group);
    }
    if let Some(artifact) = &pom.coordinate.artifact {
        properties.insert("project.artifactId".to_string(), artifact.clone());
        properties.insert("pom.artifactId".to_string(), artifact.clone());
    }
    if let Some(version) = version {
        properties.insert("project.version".to_string(), version.clone());
        properties.insert("pom.version".to_string(), version);
    }
    if let Some(parent) = &pom.parent {
        if let Some(version) = &parent.version {
            properties.insert("project.parent.version".to_string(), version.clone());
        }
        if let Some(group) = &parent.group {
            properties.insert("project.parent.groupId".to_string(), group.clone());
        }
    }
    properties
}

fn maven_effective_managed(
    path: &str,
    poms: &BTreeMap<String, MavenPom>,
    by_coordinate: &BTreeMap<(String, String), String>,
    properties: &BTreeMap<String, BTreeMap<String, String>>,
    visiting: &mut Vec<String>,
) -> BTreeMap<String, MavenCoordinate> {
    if visiting.iter().any(|entry| entry == path) || visiting.len() > 64 {
        return BTreeMap::new();
    }
    visiting.push(path.to_string());
    let pom = &poms[path];
    let mut managed = match maven_parent_path(path, pom, poms, by_coordinate) {
        Some(parent) => maven_effective_managed(&parent, poms, by_coordinate, properties, visiting),
        None => BTreeMap::new(),
    };
    let own_properties = &properties[path];
    let coordinates = pom.managed_dependencies.iter().chain(
        pom.profiles
            .iter()
            .filter(|profile| profile.active_by_default)
            .flat_map(|profile| profile.managed_dependencies.iter()),
    );
    for coordinate in coordinates {
        let group = coordinate
            .group
            .as_deref()
            .map(|group| resolve_maven_property(group, own_properties))
            .unwrap_or_default();
        let Some(artifact) = coordinate
            .artifact
            .as_deref()
            .map(|artifact| resolve_maven_property(artifact, own_properties))
        else {
            continue;
        };
        if coordinate.scope.as_deref() == Some("import") {
            let Some(target) = by_coordinate.get(&(group, artifact)) else {
                continue;
            };
            if target != path {
                for (key, value) in
                    maven_effective_managed(target, poms, by_coordinate, properties, visiting)
                {
                    managed.insert(key, value);
                }
            }
        } else {
            managed.insert(format!("{group}:{artifact}"), coordinate.clone());
        }
    }
    visiting.pop();
    managed
}

fn inventory_maven_tree(
    inventory: &mut ManifestInventory,
    poms: &[(String, String)],
) -> Result<(), ProjectError> {
    let mut parsed = BTreeMap::new();
    for (path, text) in poms {
        parsed.insert(path.clone(), parse_maven_pom(text, path)?);
    }
    let mut by_coordinate = BTreeMap::<(String, String), String>::new();
    for (path, pom) in &parsed {
        let group = pom
            .coordinate
            .group
            .as_ref()
            .or_else(|| pom.parent.as_ref().and_then(|parent| parent.group.as_ref()));
        if let (Some(group), Some(artifact)) = (group, &pom.coordinate.artifact) {
            by_coordinate
                .entry((group.clone(), artifact.clone()))
                .or_insert_with(|| path.clone());
        }
    }
    let mut properties = BTreeMap::new();
    for path in parsed.keys() {
        properties.insert(
            path.clone(),
            maven_effective_properties(path, &parsed, &by_coordinate, &mut Vec::new()),
        );
    }
    let mut managed = BTreeMap::new();
    for path in parsed.keys() {
        managed.insert(
            path.clone(),
            maven_effective_managed(path, &parsed, &by_coordinate, &properties, &mut Vec::new()),
        );
    }
    for (path, pom) in &parsed {
        inventory.manifest("maven", "package", path);
        let pom_properties = &properties[path];
        let group = pom
            .coordinate
            .group
            .clone()
            .or_else(|| pom.parent.as_ref().and_then(|parent| parent.group.clone()));
        let artifact = pom.coordinate.artifact.clone();
        let version = pom
            .coordinate
            .version
            .as_deref()
            .map(|version| resolve_maven_property(version, pom_properties))
            .or_else(|| {
                pom.parent
                    .as_ref()
                    .and_then(|parent| parent.version.clone())
            });
        if let Some(artifact) = &artifact {
            inventory.package(
                "maven",
                &format!("{}.{artifact}", group.clone().unwrap_or_default()),
                version,
                path,
            );
        }
        for module in &pom.modules {
            let target = format!("{}/pom.xml", module.trim_end_matches('/'));
            inventory.local_edge(path, &target, module);
        }
        if pom.parent.is_some() && maven_parent_path(path, pom, &parsed, &by_coordinate).is_none() {
            if let Some(parent) = &pom.parent {
                inventory.unsupported(
                    path,
                    format!(
                        "parent POM {}:{}:{} is not in the project; inherited properties and dependencyManagement are not merged",
                        parent.group.as_deref().unwrap_or("?"),
                        parent.artifact.as_deref().unwrap_or("?"),
                        parent.version.as_deref().unwrap_or("?")
                    ),
                );
            }
        }
        for profile in &pom.profiles {
            if profile.active_by_default {
                continue;
            }
            inventory.unsupported(
                path,
                format!(
                    "Maven profile `{}` is not active by default (activation: {}); its dependencies are not merged",
                    if profile.id.is_empty() {
                        "unnamed"
                    } else {
                        &profile.id
                    },
                    if profile.activations.is_empty() {
                        "none declared".to_string()
                    } else {
                        profile.activations.join(", ")
                    }
                ),
            );
        }
        for coordinate in &pom.managed_dependencies {
            if coordinate.scope.as_deref() != Some("import") {
                continue;
            }
            let group = coordinate
                .group
                .as_deref()
                .map(|group| resolve_maven_property(group, pom_properties))
                .unwrap_or_default();
            let artifact = coordinate
                .artifact
                .as_deref()
                .map(|artifact| resolve_maven_property(artifact, pom_properties))
                .unwrap_or_default();
            if !by_coordinate.contains_key(&(group.clone(), artifact.clone())) {
                inventory.unsupported(
                    path,
                    format!(
                        "imported BOM {group}:{artifact} is not in the project; its dependencyManagement is not merged"
                    ),
                );
            }
        }
        let from = format!(
            "maven:{}.{}",
            group.unwrap_or_default(),
            artifact.unwrap_or_default()
        );
        let mut dependencies = pom.dependencies.clone();
        for profile in &pom.profiles {
            if profile.active_by_default {
                dependencies.extend(profile.dependencies.clone());
            }
        }
        let managed_for_pom = &managed[path];
        for dependency in dependencies {
            let Some(artifact) = dependency.artifact else {
                continue;
            };
            let name = format!(
                "{}:{artifact}",
                dependency.group.as_deref().unwrap_or_default()
            );
            let requirement = dependency
                .version
                .as_deref()
                .map(|version| resolve_maven_property(version, pom_properties))
                .or_else(|| {
                    managed_for_pom
                        .get(&name)
                        .and_then(|coordinate| coordinate.version.as_deref())
                        .map(|version| resolve_maven_property(version, pom_properties))
                });
            let mut record = ManifestDependency::new("maven", &name);
            record.resolved_version = requirement
                .as_ref()
                .filter(|version| !version.contains("${"))
                .cloned();
            record.requirement = requirement;
            record.dependency_kind = match dependency.scope.as_deref() {
                Some("test") => "dev",
                Some("provided") | Some("system") => "optional",
                Some("runtime") => "runtime",
                _ => "runtime",
            }
            .to_string();
            if dependency.optional {
                record.dependency_kind = "optional".to_string();
            }
            if record.requirement.is_none() {
                inventory.unsupported(
                    path,
                    format!("version of `{name}` is neither declared nor managed"),
                );
            } else if record
                .requirement
                .as_deref()
                .is_some_and(|requirement| requirement.contains("${"))
            {
                inventory.unsupported(
                    path,
                    format!(
                        "version of `{name}` stays unresolved: {}",
                        record.requirement.as_deref().unwrap_or_default()
                    ),
                );
            }
            inventory.edge(&from, &format!("maven:{name}"), "declared");
            inventory.dependency(record);
        }
    }
    Ok(())
}

fn inventory_gradle(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
    catalog: &GradleCatalog,
) -> Result<(), ProjectError> {
    let gradle = parse_gradle(text, manifest)?;
    inventory.manifest(
        "gradle",
        if manifest.contains("settings") {
            "workspace"
        } else {
            "build"
        },
        manifest,
    );
    if let Some(name) = &gradle.name {
        inventory.package("gradle", name, None, manifest);
    }
    for module in &gradle.included_modules {
        for candidate in ["build.gradle", "build.gradle.kts"] {
            let target = if module.is_empty() {
                candidate.to_string()
            } else {
                format!("{module}/{candidate}")
            };
            inventory.local_edge(manifest, &target, module);
        }
    }
    for (configuration, notation, project_path) in gradle.dependencies {
        if project_path.is_some() {
            continue;
        }
        let catalog_alias = notation
            .strip_prefix("libs.")
            .map(|alias| alias.split('.').collect::<Vec<_>>().join("-"));
        let mut catalog_version_missing = false;
        let notation = match catalog_alias {
            Some(alias) => match catalog.libraries.get(&alias) {
                Some((group, artifact, version)) => {
                    catalog_version_missing = version.is_none();
                    match version {
                        Some(version) => format!("{group}:{artifact}:{version}"),
                        None => format!("{group}:{artifact}"),
                    }
                }
                None => {
                    inventory.unsupported(
                        manifest,
                        format!(
                            "dependency `{notation}` is not a `group:artifact[:version]` coordinate (version catalog, file or platform dependency); not modeled"
                        ),
                    );
                    continue;
                }
            },
            None => notation,
        };
        let mut parts = notation.split(':');
        let group = parts.next().unwrap_or("");
        let Some(artifact) = parts.next() else {
            inventory.unsupported(
                manifest,
                format!(
                    "dependency `{notation}` is not a `group:artifact[:version]` coordinate (version catalog, file or platform dependency); not modeled"
                ),
            );
            continue;
        };
        let version = parts.next();
        let name = format!("{group}:{artifact}");
        let mut dependency = ManifestDependency::new("gradle", &name);
        dependency.requirement = version.map(str::to_string);
        dependency.resolved_version = version
            .filter(|version| !version.contains('$'))
            .map(str::to_string);
        dependency.dependency_kind = match configuration.as_str() {
            "testImplementation" | "testRuntimeOnly" | "testCompileOnly" => "dev",
            "classpath" | "annotationProcessor" | "kapt" => "build",
            "compileOnly" => "optional",
            _ => "runtime",
        }
        .to_string();
        if version.is_some_and(|version| version.contains('$')) {
            inventory.unsupported(
                manifest,
                format!("version of `{name}` is a Gradle variable and stays unresolved"),
            );
        } else if catalog_version_missing {
            inventory.unsupported(
                manifest,
                format!("version of `{name}` is not declared in the Gradle version catalog"),
            );
        }
        inventory.dependency(dependency);
    }
    Ok(())
}

fn inventory_dotnet_project(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let project = parse_dotnet_project(text, manifest)?;
    inventory.manifest("dotnet", "project", manifest);
    let name = project
        .assembly_name
        .clone()
        .or_else(|| {
            Path::new(manifest)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| manifest.to_string());
    inventory.package("dotnet", &name, None, manifest);
    for (package, version) in project.packages {
        let mut dependency = ManifestDependency::new("dotnet", &package);
        dependency.requirement = version;
        dependency.environment = project
            .target_frameworks
            .first()
            .map(|framework| format!("target: {framework}"));
        inventory.dependency(dependency);
    }
    for reference in project.project_references {
        let reference = reference.replace('\\', "/");
        if let Some(target) = resolve_relative_manifest_path(manifest, &reference, "") {
            inventory.local_edge(manifest, &target, &reference);
        }
    }
    Ok(())
}

fn inventory_solution(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    inventory.manifest("dotnet", "solution", manifest);
    for (name, path) in parse_solution(text, manifest)? {
        if let Some(target) = resolve_relative_manifest_path(manifest, &path, "") {
            inventory.package("dotnet", &name, None, &target);
            inventory.local_edge(manifest, &target, &name);
        }
    }
    Ok(())
}

fn inventory_swift_package(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let package = parse_swift_package(text, manifest)?;
    inventory.manifest("swift", "package", manifest);
    if let Some(name) = &package.name {
        inventory.package("swift", name, None, manifest);
    }
    for (name, source, reference, requirement) in package.dependencies {
        let mut dependency = ManifestDependency::new("swift", &name);
        dependency.source = source.clone();
        dependency.requirement = requirement;
        match source.as_str() {
            "path" => {
                if let Some(reference) = &reference {
                    dependency.path = Some(reference.clone());
                    if let Some(target) =
                        resolve_relative_manifest_path(manifest, reference, "Package.swift")
                    {
                        inventory.local_edge(manifest, &target, &name);
                    }
                }
            }
            "url" => dependency.path = reference,
            _ => {}
        }
        inventory.dependency(dependency);
    }
    Ok(())
}

fn inventory_cmake(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let commands = cmake_commands(text, manifest)?;
    inventory.manifest("cmake", "build", manifest);
    for (name, arguments) in commands {
        match name.as_str() {
            "project" => {
                if let Some(name) = arguments.first() {
                    inventory.package("cmake", name, None, manifest);
                }
            }
            "add_subdirectory" => {
                if let Some(directory) = arguments.first() {
                    let target = format!("{directory}/CMakeLists.txt");
                    inventory.local_edge(manifest, &target, directory);
                }
            }
            "find_package" => {
                if let Some(name) = arguments.first() {
                    let mut dependency = ManifestDependency::new("cmake", name);
                    dependency.dependency_kind = "build".to_string();
                    dependency.requirement = arguments.get(1).cloned();
                    inventory.dependency(dependency);
                }
            }
            "add_executable" | "add_library" => {
                if let Some(name) = arguments.first() {
                    inventory.package("cmake", name, None, manifest);
                }
            }
            "target_link_libraries" => {
                for argument in arguments.iter().skip(1) {
                    if argument.starts_with("PRIVATE")
                        || argument.starts_with("PUBLIC")
                        || argument.starts_with("INTERFACE")
                    {
                        continue;
                    }
                    let mut dependency = ManifestDependency::new("cmake", argument);
                    dependency.dependency_kind = "build".to_string();
                    inventory.dependency(dependency);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn inventory_meson(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let commands = cmake_commands(text, manifest)?;
    inventory.manifest("meson", "build", manifest);
    for (name, arguments) in commands {
        match name.as_str() {
            "project" => {
                if let Some(name) = arguments.first() {
                    inventory.package("meson", name, None, manifest);
                }
            }
            "subdir" => {
                if let Some(directory) = arguments.first() {
                    let target = format!("{directory}/meson.build");
                    inventory.local_edge(manifest, &target, directory);
                }
            }
            "dependency" => {
                if let Some(name) = arguments.first() {
                    let mut dependency = ManifestDependency::new("meson", name);
                    dependency.dependency_kind = "build".to_string();
                    dependency.requirement = arguments
                        .iter()
                        .position(|argument| argument == "version:")
                        .and_then(|index| arguments.get(index + 1))
                        .cloned();
                    inventory.dependency(dependency);
                }
            }
            "executable" | "library" | "shared_library" | "static_library" => {
                if let Some(name) = arguments.first() {
                    inventory.package("meson", name, None, manifest);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn inventory_pubspec(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let pubspec = parse_pubspec(text, manifest)?;
    inventory.manifest("dart", "package", manifest);
    if let Some(name) = &pubspec.name {
        inventory.package("dart", name, pubspec.version.clone(), manifest);
    }
    for dependency in pubspec.dependencies {
        if dependency.source == "path" {
            if let Some(path) = &dependency.path {
                if let Some(target) = resolve_relative_manifest_path(manifest, path, "pubspec.yaml")
                {
                    inventory.local_edge(manifest, &target, &dependency.name);
                }
            }
        }
        inventory.dependency(dependency);
    }
    Ok(())
}

fn inventory_pubspec_lock(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    inventory.manifest("dart", "lockfile", manifest);
    let mut in_packages = false;
    let mut pending: Option<(ManifestDependency, String, Option<String>)> = None;
    let finish = |pending: &mut Option<(ManifestDependency, String, Option<String>)>,
                  inventory: &mut ManifestInventory,
                  manifest: &str| {
        if let Some((mut dependency, source, path)) = pending.take() {
            dependency.source = if source == "hosted" {
                "lockfile".to_string()
            } else {
                source.clone()
            };
            if source == "path" {
                if let Some(path) = &path {
                    dependency.path = Some(path.clone());
                    if let Some(target) =
                        resolve_relative_manifest_path(manifest, path, "pubspec.yaml")
                    {
                        inventory.local_edge(manifest, &target, &dependency.name);
                    }
                }
            }
            inventory.dependency(dependency);
        }
    };
    for raw in text.lines() {
        if raw.trim().is_empty() || raw.trim_start().starts_with('#') {
            continue;
        }
        let indent = raw.len() - raw.trim_start().len();
        let line = raw.trim();
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = unquote(value.trim());
        if indent == 0 {
            finish(&mut pending, inventory, manifest);
            in_packages = key == "packages";
        } else if in_packages && indent == 2 {
            finish(&mut pending, inventory, manifest);
            pending = Some((
                ManifestDependency::new("dart", key),
                "hosted".to_string(),
                None,
            ));
        } else if let Some((dependency, source, path)) = pending.as_mut() {
            match key {
                "dependency" => {
                    dependency.dependency_kind = if value.contains("dev") {
                        "dev".to_string()
                    } else if value.contains("transitive") {
                        "indirect".to_string()
                    } else {
                        "runtime".to_string()
                    }
                }
                "source" => *source = value,
                "version" => dependency.resolved_version = Some(value),
                "sha256" => dependency.checksum = Some(format!("sha256:{value}")),
                "path" => *path = Some(value),
                _ => {}
            }
        }
    }
    finish(&mut pending, inventory, manifest);
    Ok(())
}

fn strip_jsonc(text: &str) -> String {
    let mut without_comments = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(character) = chars.next() {
        if in_string {
            without_comments.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => {
                in_string = true;
                without_comments.push(character);
            }
            '/' if chars.peek() == Some(&'/') => {
                while chars.peek().is_some_and(|character| *character != '\n') {
                    chars.next();
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                while let Some(character) = chars.next() {
                    if character == '*' && chars.peek() == Some(&'/') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => without_comments.push(character),
        }
    }
    let mut result = String::with_capacity(without_comments.len());
    let mut index = 0;
    while index < without_comments.len() {
        let character = without_comments[index..].chars().next().unwrap();
        if character == ',' {
            let mut lookahead = index + 1;
            while lookahead < without_comments.len() {
                let next = without_comments[lookahead..].chars().next().unwrap();
                if !next.is_whitespace() {
                    break;
                }
                lookahead += next.len_utf8();
            }
            if lookahead < without_comments.len() {
                let next = without_comments[lookahead..].chars().next().unwrap();
                if next == '}' || next == ']' {
                    index += 1;
                    continue;
                }
            }
        }
        result.push(character);
        index += character.len_utf8();
    }
    result
}

/// Bounded YAML subset used by lockfile adapters: block mappings, block
/// sequences and quoted or plain scalars. Flow collections (`{a: b}`,
/// `[a, b]`) are kept as raw scalar text; callers extract fields explicitly
/// with [`flow_mapping_field`]. Anchors, aliases, tags and block scalars are
/// rejected rather than guessed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum YamlValue {
    Scalar(String),
    Mapping(BTreeMap<String, YamlValue>),
    Sequence(Vec<YamlValue>),
}

impl YamlValue {
    fn as_str(&self) -> Option<&str> {
        match self {
            YamlValue::Scalar(value) => Some(value),
            _ => None,
        }
    }

    fn as_mapping(&self) -> Option<&BTreeMap<String, YamlValue>> {
        match self {
            YamlValue::Mapping(entries) => Some(entries),
            _ => None,
        }
    }
}

/// Read one field from a value that is either a parsed mapping or a flow
/// mapping kept as raw text (`{integrity: sha512-..., tarball: ...}`).
fn yaml_field(value: Option<&YamlValue>, key: &str) -> Option<String> {
    match value? {
        YamlValue::Mapping(entries) => entries
            .get(key)
            .and_then(YamlValue::as_str)
            .map(str::to_string),
        YamlValue::Scalar(raw) => flow_mapping_field(raw, key),
        _ => None,
    }
}

fn flow_mapping_field(raw: &str, key: &str) -> Option<String> {
    let raw = raw.trim();
    let inner = raw.strip_prefix('{').unwrap_or(raw);
    let inner = inner.strip_suffix('}').unwrap_or(inner);
    for part in inner.split(',') {
        let Some((name, value)) = part.split_once(':') else {
            continue;
        };
        if name.trim().trim_matches(|c| c == '\'' || c == '"') != key {
            continue;
        }
        let value = value.trim().trim_matches(|c| c == '\'' || c == '"');
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

const MAX_YAML_DEPTH: usize = 64;

struct YamlLine {
    number: usize,
    indent: usize,
    content: String,
}

fn yaml_lines(text: &str, manifest: &str) -> Result<Vec<YamlLine>, ProjectError> {
    let mut lines = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let number = index + 1;
        let raw = raw.trim_end_matches('\r');
        let indent = raw.len() - raw.trim_start_matches([' ', '\t']).len();
        if raw[..indent].contains('\t') {
            return Err(ProjectError::Scan(format!(
                "{manifest}:{number}: tabs are unsupported in YAML"
            )));
        }
        let stripped = strip_yaml_comment(raw);
        let trimmed = stripped.trim();
        if trimmed.is_empty() || trimmed == "---" || trimmed == "..." || trimmed.starts_with('%') {
            continue;
        }
        let indent = stripped.len() - stripped.trim_start().len();
        let content = stripped[indent..].to_string();
        if let Some(rest) = content.strip_prefix("- ") {
            let rest = rest.trim_start();
            if !rest.is_empty() && split_yaml_key(rest, manifest, number).is_ok() {
                lines.push(YamlLine {
                    number,
                    indent,
                    content: "-".to_string(),
                });
                lines.push(YamlLine {
                    number,
                    indent: indent + 2,
                    content: rest.to_string(),
                });
                continue;
            }
        }
        lines.push(YamlLine {
            number,
            indent,
            content,
        });
    }
    Ok(lines)
}

fn parse_yaml_subset(text: &str, manifest: &str) -> Result<YamlValue, ProjectError> {
    let lines = yaml_lines(text, manifest)?;
    if lines.is_empty() {
        return Ok(YamlValue::Mapping(BTreeMap::new()));
    }
    let mut index = 0;
    let indent = lines[0].indent;
    let value = parse_yaml_node(&lines, &mut index, indent, manifest, 0)?;
    if index < lines.len() {
        return Err(ProjectError::Scan(format!(
            "{manifest}:{}: unexpected indentation",
            lines[index].number
        )));
    }
    Ok(value)
}

fn parse_yaml_node(
    lines: &[YamlLine],
    index: &mut usize,
    indent: usize,
    manifest: &str,
    depth: usize,
) -> Result<YamlValue, ProjectError> {
    if depth > MAX_YAML_DEPTH {
        return Err(ProjectError::Scan(format!(
            "{manifest}: YAML nesting exceeds {MAX_YAML_DEPTH} levels"
        )));
    }
    if lines[*index].content == "-" || lines[*index].content.starts_with("- ") {
        let mut items = Vec::new();
        while *index < lines.len()
            && lines[*index].indent == indent
            && (lines[*index].content == "-" || lines[*index].content.starts_with("- "))
        {
            let line = &lines[*index];
            let rest = line.content[1..].trim_start().to_string();
            let number = line.number;
            *index += 1;
            if rest.is_empty() {
                let value = if *index < lines.len() && lines[*index].indent > indent {
                    let child = lines[*index].indent;
                    parse_yaml_node(lines, index, child, manifest, depth + 1)?
                } else {
                    YamlValue::Scalar(String::new())
                };
                items.push(value);
            } else {
                items.push(YamlValue::Scalar(yaml_scalar(&rest, manifest, number)?));
            }
        }
        return Ok(YamlValue::Sequence(items));
    }
    let mut entries = BTreeMap::new();
    while *index < lines.len() && lines[*index].indent >= indent {
        let line = &lines[*index];
        if line.indent > indent {
            return Err(ProjectError::Scan(format!(
                "{manifest}:{}: unexpected indentation",
                line.number
            )));
        }
        if line.content == "-" || line.content.starts_with("- ") {
            return Err(ProjectError::Scan(format!(
                "{manifest}:{}: sequence entry inside a mapping",
                line.number
            )));
        }
        let (key, rest) = split_yaml_key(&line.content, manifest, line.number)?;
        let number = line.number;
        *index += 1;
        if entries.contains_key(&key) {
            return Err(ProjectError::Scan(format!(
                "{manifest}:{number}: duplicate YAML key `{key}`"
            )));
        }
        let value = if rest.is_empty() {
            if *index < lines.len() && lines[*index].indent > indent {
                let child = lines[*index].indent;
                parse_yaml_node(lines, index, child, manifest, depth + 1)?
            } else {
                YamlValue::Scalar(String::new())
            }
        } else {
            if matches!(rest.as_str(), "|" | ">" | "|-" | ">-" | "|+" | ">+") {
                return Err(ProjectError::Scan(format!(
                    "{manifest}:{number}: YAML block scalars are unsupported"
                )));
            }
            if rest.starts_with('&') || rest.starts_with('*') {
                return Err(ProjectError::Scan(format!(
                    "{manifest}:{number}: YAML anchors and aliases are unsupported"
                )));
            }
            YamlValue::Scalar(yaml_scalar(&rest, manifest, number)?)
        };
        entries.insert(key, value);
    }
    Ok(YamlValue::Mapping(entries))
}

/// Unquote a YAML scalar. Plain scalars are returned as written; flow
/// collections stay raw text.
fn yaml_scalar(value: &str, manifest: &str, number: usize) -> Result<String, ProjectError> {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix('"') {
        if !rest.ends_with('"') {
            return Err(ProjectError::Scan(format!(
                "{manifest}:{number}: unterminated quoted YAML scalar"
            )));
        }
        return serde_json::from_str::<String>(value).map_err(|error| {
            ProjectError::Scan(format!(
                "{manifest}:{number}: invalid quoted YAML scalar: {error}"
            ))
        });
    }
    if let Some(rest) = value.strip_prefix('\'') {
        if !rest.ends_with('\'') {
            return Err(ProjectError::Scan(format!(
                "{manifest}:{number}: unterminated quoted YAML scalar"
            )));
        }
        return Ok(rest[..rest.len() - 1].replace("''", "'"));
    }
    Ok(value.to_string())
}

fn split_yaml_key(
    line: &str,
    manifest: &str,
    number: usize,
) -> Result<(String, String), ProjectError> {
    if let Some(rest) = line.strip_prefix('"') {
        let mut escaped = false;
        for (offset, character) in rest.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            match character {
                '\\' => escaped = true,
                '"' => {
                    let key =
                        serde_json::from_str::<String>(&line[..offset + 2]).map_err(|error| {
                            ProjectError::Scan(format!(
                                "{manifest}:{number}: invalid quoted YAML key: {error}"
                            ))
                        })?;
                    let after = line[offset + 2..].trim_start();
                    let Some(after) = after.strip_prefix(':') else {
                        return Err(ProjectError::Scan(format!(
                            "{manifest}:{number}: expected `:` after YAML key"
                        )));
                    };
                    return Ok((key, after.trim().to_string()));
                }
                _ => {}
            }
        }
        return Err(ProjectError::Scan(format!(
            "{manifest}:{number}: unterminated quoted YAML key"
        )));
    }
    if let Some(rest) = line.strip_prefix('\'') {
        let mut characters = rest.char_indices().peekable();
        while let Some((offset, character)) = characters.next() {
            if character != '\'' {
                continue;
            }
            if characters.peek().is_some_and(|(_, next)| *next == '\'') {
                characters.next();
                continue;
            }
            let key = rest[..offset].replace("''", "'");
            let after = line[offset + 2..].trim_start();
            let Some(after) = after.strip_prefix(':') else {
                return Err(ProjectError::Scan(format!(
                    "{manifest}:{number}: expected `:` after YAML key"
                )));
            };
            return Ok((key, after.trim().to_string()));
        }
        return Err(ProjectError::Scan(format!(
            "{manifest}:{number}: unterminated quoted YAML key"
        )));
    }
    let (key, rest) = match line.find(": ") {
        Some(colon) => (&line[..colon], &line[colon + 2..]),
        None => match line.strip_suffix(':') {
            Some(key) => (key, ""),
            None => {
                return Err(ProjectError::Scan(format!(
                    "{manifest}:{number}: expected `key: value` YAML entry"
                )))
            }
        },
    };
    let key = key.trim();
    if key.is_empty() {
        return Err(ProjectError::Scan(format!(
            "{manifest}:{number}: empty YAML key"
        )));
    }
    if key.contains(": ") {
        return Err(ProjectError::Scan(format!(
            "{manifest}:{number}: unsupported plain YAML key `{key}`"
        )));
    }
    Ok((key.to_string(), rest.trim().to_string()))
}

/// First spec token of a Yarn classic line such as `"@scope/name" "^1.0"`.
fn first_spec_token(line: &str) -> &str {
    let line = line.trim();
    if let Some(rest) = line.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return &line[..end + 2];
        }
    }
    line.split_whitespace().next().unwrap_or(line)
}

/// Package name from an npm-style spec such as `@scope/name@^1.0.0` or
/// `name@npm:1.0.0(peer@2)`. The version part is dropped.
fn npm_spec_name(spec: &str) -> Option<String> {
    let spec = spec.trim().trim_matches('"');
    if spec.is_empty() {
        return None;
    }
    let index = if let Some(rest) = spec.strip_prefix('@') {
        rest.find('@').map(|index| index + 1)
    } else {
        spec.find('@')
    };
    let name = match index {
        Some(index) => &spec[..index],
        None => spec,
    };
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

fn split_quoted_commas(value: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut start = 0;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (index, character) in value.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, character) {
            (Some('"'), '\\') => escaped = true,
            (Some(active), value) if active == value => quote = None,
            (None, '\'' | '"') => quote = Some(character),
            (None, ',') => {
                items.push(value[start..index].trim().to_string());
                start = index + 1;
            }
            _ => {}
        }
    }
    if start < value.len() {
        items.push(value[start..].trim().to_string());
    }
    items.retain(|item| !item.is_empty());
    items
}

fn inventory_bun_lock(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    inventory.manifest("bun", "lockfile", manifest);
    let normalized = strip_jsonc(text);
    let value = serde_json::from_str::<serde_json::Value>(&normalized)
        .map_err(|error| ProjectError::Scan(format!("invalid Bun lockfile {manifest}: {error}")))?;
    if let Some(workspaces) = value
        .get("workspaces")
        .and_then(serde_json::Value::as_object)
    {
        for (path, entry) in workspaces {
            if path.is_empty() {
                continue;
            }
            if let Some(name) = entry.get("name").and_then(serde_json::Value::as_str) {
                inventory.package(
                    "bun",
                    name,
                    entry
                        .get("version")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string),
                    &format!("{path}/package.json"),
                );
            }
        }
    } else {
        inventory.unsupported(manifest, "Bun lockfile has no `workspaces` section");
    }
    if let Some(packages) = value.get("packages").and_then(serde_json::Value::as_object) {
        for (name, entry) in packages {
            let Some(fields) = entry.as_array() else {
                inventory.unsupported(
                    manifest,
                    format!("Bun package `{name}` has an unexpected shape"),
                );
                continue;
            };
            let resolution = fields.first().and_then(serde_json::Value::as_str);
            let mut dependency = ManifestDependency::new("bun", name);
            dependency.source = "lockfile".to_string();
            dependency.resolved_version = resolution.and_then(|resolution| {
                resolution
                    .rsplit_once('@')
                    .map(|(_, version)| version.to_string())
            });
            dependency.checksum = fields
                .iter()
                .filter_map(serde_json::Value::as_str)
                .find(|value| value.starts_with("sha512-") || value.starts_with("sha1-"))
                .map(str::to_string);
            dependency.dependency_kind = "indirect".to_string();
            inventory.dependency(dependency);
        }
    }
    Ok(())
}

fn inventory_yarn_lock(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    inventory.manifest("yarn", "lockfile", manifest);
    let classic = text
        .lines()
        .take(200)
        .any(|line| line.trim() == "# yarn lockfile v1")
        || text.lines().any(|line| {
            line.starts_with("  ")
                && line
                    .trim_start()
                    .strip_prefix("version ")
                    .is_some_and(|rest| rest.trim_start().starts_with('"'))
        });
    if classic {
        inventory_yarn_classic(inventory, manifest, text)
    } else {
        inventory_yarn_berry(inventory, manifest, text)
    }
}

/// Yarn v1 `yarn.lock`: an indentation-based block format, not YAML.
fn inventory_yarn_classic(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let mut current: Option<ManifestDependency> = None;
    let mut in_dependencies = false;
    let mut count = 0usize;
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 0 {
            if let Some(dependency) = current.take() {
                inventory.dependency(dependency);
            }
            in_dependencies = false;
            let header = line.trim_end().trim_end_matches(':');
            let specs = split_quoted_commas(header);
            let Some(first) = specs.first() else {
                continue;
            };
            let Some(name) = npm_spec_name(first) else {
                inventory.unsupported(
                    manifest,
                    format!("Yarn entry `{first}` has no package name"),
                );
                continue;
            };
            count += 1;
            if count > MAX_INVENTORY_DEPENDENCIES {
                return Err(ProjectError::Scan(format!(
                    "{manifest}: dependency inventory exceeds the {MAX_INVENTORY_DEPENDENCIES}-entry limit"
                )));
            }
            let mut dependency = ManifestDependency::new("npm", &name);
            dependency.source = "lockfile".to_string();
            dependency.dependency_kind = "indirect".to_string();
            current = Some(dependency);
            continue;
        }
        let Some(dependency) = current.as_mut() else {
            continue;
        };
        let trimmed = line.trim();
        if indent == 2 {
            if let Some(value) = trimmed.strip_prefix("version ") {
                dependency.resolved_version = Some(value.trim().trim_matches('"').to_string());
            } else if let Some(value) = trimmed.strip_prefix("resolved ") {
                let value = value.trim().trim_matches('"');
                if let Some(path) = value.strip_prefix("file:") {
                    dependency.source = "path".to_string();
                    dependency.path = Some(path.to_string());
                } else if value.starts_with("git") || value.contains(".git#") {
                    dependency.source = "git".to_string();
                    dependency.path = Some(value.to_string());
                }
            } else if let Some(value) = trimmed.strip_prefix("integrity ") {
                dependency.checksum = Some(value.trim().to_string());
            }
            in_dependencies = trimmed == "dependencies:"
                || trimmed == "optionalDependencies:"
                || trimmed == "peerDependencies:";
        } else if indent >= 4 && in_dependencies {
            if let Some(name) = npm_spec_name(first_spec_token(trimmed)) {
                let from = identity(
                    "npm",
                    &dependency.name,
                    dependency.resolved_version.as_deref(),
                );
                inventory.edge(&from, &format!("npm:{name}"), "resolved");
            }
        }
    }
    if let Some(dependency) = current.take() {
        inventory.dependency(dependency);
    }
    Ok(())
}

/// Yarn Berry (`yarn.lock` v2+): a YAML mapping of resolution specs.
fn inventory_yarn_berry(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let root = parse_yaml_subset(text, manifest)?;
    let Some(entries) = root.as_mapping() else {
        return Err(ProjectError::Scan(format!(
            "{manifest}: Yarn lockfile is not a YAML mapping"
        )));
    };
    let mut count = 0usize;
    for (spec, entry) in entries {
        if spec == "__metadata" {
            continue;
        }
        let Some(entry) = entry.as_mapping() else {
            inventory.unsupported(manifest, format!("Yarn entry `{spec}` is not a mapping"));
            continue;
        };
        count += 1;
        if count > MAX_INVENTORY_DEPENDENCIES {
            return Err(ProjectError::Scan(format!(
                "{manifest}: dependency inventory exceeds the {MAX_INVENTORY_DEPENDENCIES}-entry limit"
            )));
        }
        let Some(name) = npm_spec_name(spec) else {
            inventory.unsupported(manifest, format!("Yarn entry `{spec}` has no package name"));
            continue;
        };
        let mut dependency = ManifestDependency::new("npm", &name);
        dependency.source = "lockfile".to_string();
        dependency.dependency_kind = "indirect".to_string();
        dependency.resolved_version = entry
            .get("version")
            .and_then(YamlValue::as_str)
            .map(str::to_string);
        dependency.checksum = entry
            .get("checksum")
            .and_then(YamlValue::as_str)
            .map(str::to_string);
        if let Some(resolution) = entry.get("resolution").and_then(YamlValue::as_str) {
            if resolution.contains("@workspace:") || resolution.contains("@file:") {
                dependency.source = "workspace".to_string();
                dependency.path = resolution
                    .split_once('@')
                    .map(|(_, location)| location.to_string());
            }
        }
        if entry.get("linkType").and_then(YamlValue::as_str) == Some("soft") {
            dependency.source = "workspace".to_string();
        }
        let from = identity("npm", &name, dependency.resolved_version.as_deref());
        for section in ["dependencies", "optionalDependencies", "peerDependencies"] {
            let Some(children) = entry.get(section).and_then(YamlValue::as_mapping) else {
                continue;
            };
            for child in children.keys() {
                if let Some(child) = npm_spec_name(child) {
                    inventory.edge(&from, &format!("npm:{child}"), "resolved");
                }
            }
        }
        inventory.dependency(dependency);
    }
    Ok(())
}

fn inventory_pnpm_lock(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let root = parse_yaml_subset(text, manifest)?;
    let Some(entries) = root.as_mapping() else {
        return Err(ProjectError::Scan(format!(
            "{manifest}: pnpm lockfile is not a YAML mapping"
        )));
    };
    inventory.manifest("pnpm", "lockfile", manifest);
    if entries.get("lockfileVersion").is_none() {
        inventory.unsupported(
            manifest,
            "pnpm lockfile has no `lockfileVersion`; package keys are parsed on a best-effort basis",
        );
    }
    if let Some(importers) = entries.get("importers") {
        let Some(importers) = importers.as_mapping() else {
            inventory.unsupported(manifest, "pnpm `importers` section is not a mapping");
            return Ok(());
        };
        for (importer, table) in importers {
            if let Some(table) = table.as_mapping() {
                record_pnpm_importer(inventory, importer, table);
            }
        }
    } else {
        let mut table = BTreeMap::new();
        for section in [
            "dependencies",
            "devDependencies",
            "optionalDependencies",
            "peerDependencies",
        ] {
            if let Some(value) = entries.get(section) {
                table.insert(section.to_string(), value.clone());
            }
        }
        record_pnpm_importer(inventory, ".", &table);
    }
    let Some(packages) = entries.get("packages") else {
        return Ok(());
    };
    let Some(packages) = packages.as_mapping() else {
        inventory.unsupported(manifest, "pnpm `packages` section is not a mapping");
        return Ok(());
    };
    let mut count = 0usize;
    for (key, entry) in packages {
        count += 1;
        if count > MAX_INVENTORY_DEPENDENCIES {
            return Err(ProjectError::Scan(format!(
                "{manifest}: dependency inventory exceeds the {MAX_INVENTORY_DEPENDENCIES}-entry limit"
            )));
        }
        let Some((name, version)) = pnpm_package_key(key) else {
            inventory.unsupported(
                manifest,
                format!("pnpm package key `{key}` is not a `name@version` entry"),
            );
            continue;
        };
        let mut dependency = ManifestDependency::new("npm", &name);
        dependency.source = "lockfile".to_string();
        dependency.resolved_version = version.clone();
        dependency.dependency_kind = "indirect".to_string();
        if let Some(entry) = entry.as_mapping() {
            dependency.checksum = yaml_field(entry.get("resolution"), "integrity");
            if let Some(tarball) = yaml_field(entry.get("resolution"), "tarball") {
                if tarball.starts_with("file:") {
                    dependency.source = "path".to_string();
                    dependency.path = Some(tarball);
                }
            }
            if entry.get("dev").and_then(YamlValue::as_str) == Some("true") {
                dependency.dependency_kind = "dev".to_string();
            } else if entry.get("optional").and_then(YamlValue::as_str) == Some("true") {
                dependency.dependency_kind = "optional".to_string();
            }
            if let Some(deprecated) = entry
                .get("deprecated")
                .and_then(YamlValue::as_str)
                .filter(|value| !value.is_empty())
            {
                dependency.advisory = Some(format!("deprecated: {deprecated}"));
            }
        }
        let from = identity("npm", &name, version.as_deref());
        if let Some(entry) = entry.as_mapping() {
            for section in ["dependencies", "optionalDependencies", "peerDependencies"] {
                if let Some(children) = entry.get(section).and_then(YamlValue::as_mapping) {
                    for child in children.keys() {
                        if let Some(child) = pnpm_dependency_name(child) {
                            inventory.edge(&from, &format!("npm:{child}"), "resolved");
                        }
                    }
                }
            }
        }
        inventory.dependency(dependency);
    }
    if let Some(snapshots) = entries.get("snapshots").and_then(YamlValue::as_mapping) {
        for (key, entry) in snapshots {
            let Some((name, version)) = pnpm_package_key(key) else {
                continue;
            };
            let Some(entry) = entry.as_mapping() else {
                continue;
            };
            let from = identity("npm", &name, version.as_deref());
            for section in ["dependencies", "optionalDependencies"] {
                if let Some(children) = entry.get(section).and_then(YamlValue::as_mapping) {
                    for child in children.keys() {
                        if let Some(child) = pnpm_dependency_name(child) {
                            inventory.edge(&from, &format!("npm:{child}"), "resolved");
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn record_pnpm_importer(
    inventory: &mut ManifestInventory,
    importer: &str,
    table: &BTreeMap<String, YamlValue>,
) {
    for (section, kind) in [
        ("dependencies", "runtime"),
        ("devDependencies", "dev"),
        ("optionalDependencies", "optional"),
        ("peerDependencies", "peer"),
    ] {
        let Some(entries) = table.get(section).and_then(YamlValue::as_mapping) else {
            continue;
        };
        for (name, value) in entries {
            let mut dependency = ManifestDependency::new("npm", name);
            match value {
                YamlValue::Mapping(entry) => {
                    dependency.requirement = entry
                        .get("specifier")
                        .and_then(YamlValue::as_str)
                        .map(str::to_string);
                    if let Some(version) = entry.get("version").and_then(YamlValue::as_str) {
                        apply_pnpm_version(&mut dependency, version);
                    }
                }
                YamlValue::Scalar(version) => {
                    dependency.requirement = Some(version.clone());
                    apply_pnpm_version(&mut dependency, version);
                }
                _ => {}
            }
            dependency.dependency_kind = kind.to_string();
            inventory.edge(
                &format!("pnpm-importer:{importer}"),
                &identity("npm", name, dependency.resolved_version.as_deref()),
                "declared",
            );
            inventory.dependency(dependency);
        }
    }
}

fn apply_pnpm_version(dependency: &mut ManifestDependency, version: &str) {
    let version = version.split('(').next().unwrap_or(version);
    if let Some(path) = version.strip_prefix("link:") {
        dependency.source = "workspace".to_string();
        dependency.path = Some(path.to_string());
    } else if let Some(path) = version.strip_prefix("file:") {
        dependency.source = "path".to_string();
        dependency.path = Some(path.to_string());
    } else if version.starts_with("http") || version.starts_with("git") {
        dependency.source = "url".to_string();
        dependency.path = Some(version.to_string());
    } else if version.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        dependency.resolved_version = Some(version.to_string());
    }
}

/// `name@version` (v6/v9) or `name/version` (v5) pnpm package key, with peer
/// suffixes and the leading slash removed.
fn pnpm_package_key(key: &str) -> Option<(String, Option<String>)> {
    let key = key.trim();
    let key = key.strip_prefix('/').unwrap_or(key);
    let key = key.split('(').next().unwrap_or(key);
    if key.is_empty() || key.starts_with("file:") || key.starts_with("link:") {
        return None;
    }
    // pnpm v5: `/name/1.2.3_peer@x` or `/@scope/name/1.2.3`.
    let mut parts = key.split('/');
    if let Some(first) = parts.next() {
        if let Some(second) = parts.next() {
            if first.starts_with('@') {
                if let Some(third) = parts.next() {
                    if third.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                        return Some((
                            format!("{first}/{second}"),
                            Some(third.split('_').next().unwrap_or(third).to_string()),
                        ));
                    }
                }
            } else if second.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                return Some((
                    first.to_string(),
                    Some(second.split('_').next().unwrap_or(second).to_string()),
                ));
            }
        }
    }
    // pnpm v6/v9: `name@version` (scoped names keep their leading `@`).
    let index = key.rfind('@')?;
    if index == 0 {
        return None;
    }
    let (name, version) = (&key[..index], &key[index + 1..]);
    if name.is_empty() || !version.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((name.to_string(), Some(version.to_string())))
}

/// Dependency name from a pnpm edge value, which may be a plain name or a
/// `name@version(peer)` key.
fn pnpm_dependency_name(value: &str) -> Option<String> {
    if let Some((name, _)) = pnpm_package_key(value) {
        return Some(name);
    }
    let value = value.trim().trim_start_matches('/');
    let value = value.split('(').next().unwrap_or(value);
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn inventory_pipfile_lock(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let value = serde_json::from_str::<serde_json::Value>(text).map_err(|error| {
        ProjectError::Scan(format!("invalid Pipfile lockfile {manifest}: {error}"))
    })?;
    inventory.manifest("python", "lockfile", manifest);
    for (section, kind) in [("default", "indirect"), ("develop", "dev")] {
        let Some(table) = value.get(section).and_then(serde_json::Value::as_object) else {
            continue;
        };
        for (name, entry) in table {
            let mut dependency = ManifestDependency::new("python", name);
            dependency.source = "lockfile".to_string();
            dependency.dependency_kind = kind.to_string();
            dependency.requirement = entry
                .get("version")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            dependency.resolved_version = dependency
                .requirement
                .as_deref()
                .and_then(|version| version.strip_prefix("=="))
                .map(str::to_string);
            dependency.checksum = entry
                .get("hashes")
                .and_then(serde_json::Value::as_array)
                .and_then(|hashes| hashes.first())
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            inventory.dependency(dependency);
        }
    }
    Ok(())
}

fn inventory_swift_resolved(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let value = serde_json::from_str::<serde_json::Value>(text).map_err(|error| {
        ProjectError::Scan(format!(
            "invalid Swift Package.resolved {manifest}: {error}"
        ))
    })?;
    inventory.manifest("swift", "lockfile", manifest);
    let pins = value
        .get("pins")
        .or_else(|| value.get("object").and_then(|object| object.get("pins")));
    for pin in pins
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        let name = pin
            .get("identity")
            .or_else(|| pin.get("package"))
            .and_then(serde_json::Value::as_str);
        let Some(name) = name else {
            continue;
        };
        let mut dependency = ManifestDependency::new("swift", name);
        dependency.source = "lockfile".to_string();
        dependency.dependency_kind = "indirect".to_string();
        dependency.resolved_version = pin
            .get("state")
            .and_then(|state| state.get("version"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        dependency.path = pin
            .get("location")
            .or_else(|| pin.get("repositoryURL"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        inventory.dependency(dependency);
    }
    Ok(())
}

fn inventory_dotnet_lock(
    inventory: &mut ManifestInventory,
    manifest: &str,
    text: &str,
) -> Result<(), ProjectError> {
    let value = serde_json::from_str::<serde_json::Value>(text).map_err(|error| {
        ProjectError::Scan(format!(
            "invalid .NET packages lockfile {manifest}: {error}"
        ))
    })?;
    inventory.manifest("dotnet", "lockfile", manifest);
    let Some(dependencies) = value
        .get("dependencies")
        .and_then(serde_json::Value::as_object)
    else {
        return Ok(());
    };
    for (framework, packages) in dependencies {
        let Some(packages) = packages.as_object() else {
            continue;
        };
        for (name, entry) in packages {
            let mut dependency = ManifestDependency::new("dotnet", name);
            dependency.source = "lockfile".to_string();
            dependency.environment = Some(format!("target: {framework}"));
            dependency.resolved_version = entry
                .get("resolved")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            dependency.checksum = entry
                .get("contentHash")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            dependency.dependency_kind = match entry.get("type").and_then(serde_json::Value::as_str)
            {
                Some("Direct") => "runtime".to_string(),
                Some("Project") => "workspace".to_string(),
                _ => "indirect".to_string(),
            };
            inventory.dependency(dependency);
        }
    }
    Ok(())
}

fn detect_local_cycles(edges: &[ProjectDependencyEdge], truncated: &mut bool) -> Vec<Vec<String>> {
    let mut adjacency = BTreeMap::<String, BTreeSet<String>>::new();
    for edge in edges {
        adjacency
            .entry(edge.source_manifest.clone())
            .or_default()
            .insert(edge.target_manifest.clone());
    }
    fn walk(
        node: &str,
        adjacency: &BTreeMap<String, BTreeSet<String>>,
        state: &mut BTreeMap<String, u8>,
        stack: &mut Vec<String>,
        cycles: &mut BTreeSet<Vec<String>>,
        truncated: &mut bool,
    ) {
        if stack.len() >= MAX_CYCLE_SEARCH_DEPTH {
            *truncated = true;
            return;
        }
        state.insert(node.to_string(), 1);
        stack.push(node.to_string());
        if let Some(neighbors) = adjacency.get(node) {
            for neighbor in neighbors {
                match state.get(neighbor).copied().unwrap_or(0) {
                    0 => walk(neighbor, adjacency, state, stack, cycles, truncated),
                    1 => {
                        if let Some(position) = stack.iter().position(|item| item == neighbor) {
                            let mut cycle = stack[position..].to_vec();
                            cycle.sort();
                            cycles.insert(cycle);
                        }
                    }
                    _ => {}
                }
            }
        }
        stack.pop();
        state.insert(node.to_string(), 2);
    }
    let mut cycles = BTreeSet::new();
    let mut state = BTreeMap::new();
    for node in adjacency.keys() {
        if state.get(node).copied().unwrap_or(0) == 0 {
            walk(
                node,
                &adjacency,
                &mut state,
                &mut Vec::new(),
                &mut cycles,
                truncated,
            );
        }
    }
    cycles.into_iter().collect()
}

fn finalize_inventory(
    root: &Path,
    inventory: &mut ManifestInventory,
    go_checksums: &BTreeMap<String, String>,
    dotnet_central: &BTreeMap<String, String>,
) {
    for dependency in &mut inventory.dependencies {
        if dependency.ecosystem == "go" {
            if let Some(version) = dependency
                .resolved_version
                .as_ref()
                .or(dependency.requirement.as_ref())
            {
                if dependency.checksum.is_none() {
                    dependency.checksum = go_checksums
                        .get(&format!("{}@{version}", dependency.name))
                        .cloned();
                }
            }
        }
        if dependency.ecosystem == "dotnet" && dependency.requirement.is_none() {
            if let Some(version) = dotnet_central.get(&dependency.name) {
                dependency.requirement = Some(version.clone());
            }
        }
    }
    // Only fill a resolved version when the lockfile data is unambiguous.
    let mut resolved = BTreeMap::<(String, String), BTreeSet<String>>::new();
    let mut lock_checksums = BTreeMap::<(String, String, String), String>::new();
    for dependency in &inventory.dependencies {
        if dependency.source == "lockfile"
            || matches!(dependency.dependency_kind.as_str(), "indirect" | "lock")
        {
            if let Some(version) = &dependency.resolved_version {
                resolved
                    .entry((dependency.ecosystem.clone(), dependency.name.clone()))
                    .or_default()
                    .insert(version.clone());
                if let Some(checksum) = &dependency.checksum {
                    lock_checksums.insert(
                        (
                            dependency.ecosystem.clone(),
                            dependency.name.clone(),
                            version.clone(),
                        ),
                        checksum.clone(),
                    );
                }
            }
        }
    }
    for dependency in &mut inventory.dependencies {
        if dependency.resolved_version.is_some() {
            continue;
        }
        let key = (dependency.ecosystem.clone(), dependency.name.clone());
        let Some(versions) = resolved.get(&key) else {
            continue;
        };
        if versions.len() != 1 {
            continue;
        }
        let version = versions.iter().next().cloned().unwrap();
        if dependency.checksum.is_none() {
            dependency.checksum = lock_checksums
                .get(&(key.0.clone(), key.1.clone(), version.clone()))
                .cloned();
        }
        dependency.resolved_version = Some(version);
    }

    inventory.manifests.sort_by(|left, right| {
        (&left.ecosystem, &left.path, &left.kind).cmp(&(&right.ecosystem, &right.path, &right.kind))
    });
    inventory.manifests.dedup();
    inventory.packages.sort_by(|left, right| {
        (&left.ecosystem, &left.name, &left.manifest).cmp(&(
            &right.ecosystem,
            &right.name,
            &right.manifest,
        ))
    });
    inventory.packages.dedup();
    inventory.dependencies.sort_by(|left, right| {
        (
            &left.ecosystem,
            &left.name,
            &left.requirement,
            &left.resolved_version,
            &left.dependency_kind,
        )
            .cmp(&(
                &right.ecosystem,
                &right.name,
                &right.requirement,
                &right.resolved_version,
                &right.dependency_kind,
            ))
    });
    inventory.dependencies.dedup();
    inventory.dependency_edges.sort_by(|left, right| {
        (&left.from, &left.to, &left.kind).cmp(&(&right.from, &right.to, &right.kind))
    });
    inventory.dependency_edges.dedup();
    inventory.local_edges.sort_by(|left, right| {
        (
            &left.source_manifest,
            &left.target_manifest,
            &left.dependency,
        )
            .cmp(&(
                &right.source_manifest,
                &right.target_manifest,
                &right.dependency,
            ))
    });
    inventory.local_edges.dedup();
    inventory.local_edges.retain(|edge| {
        let target = root.join(
            edge.target_manifest
                .replace('/', std::path::MAIN_SEPARATOR_STR),
        );
        target.is_file() || target.is_dir()
    });
    inventory.unsupported.sort();
    inventory.unsupported.dedup();
    let mut truncated = false;
    inventory.cycles = detect_local_cycles(&inventory.local_edges, &mut truncated);
    if truncated {
        inventory.unsupported.push(format!(
            "(inventory): cycle search stopped at depth {MAX_CYCLE_SEARCH_DEPTH}"
        ));
    }
    if !inventory.dependencies.is_empty() {
        inventory.unsupported.push(
            "(inventory): no registry or advisory database was queried; license/advisory fields are only filled from lockfile data"
                .to_string(),
        );
    }
}

/// Read-only, bounded manifest inventory. Package managers are never executed.
pub fn analyze_manifest_inventory(path: &Path) -> Result<ManifestInventory, ProjectError> {
    let root = canonicalize_root(path)?;
    let mut inventory = ManifestInventory::default();
    let mut go_checksums = BTreeMap::<String, String>::new();
    let mut dotnet_central = BTreeMap::<String, String>::new();
    let mut maven_poms = Vec::<(String, String)>::new();
    let mut gradle_files = Vec::<(String, String)>::new();
    let mut gradle_catalog_files = Vec::<(String, String)>::new();
    let mut entries_scanned = 0usize;
    let walker = WalkDir::new(&root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || !entry.file_type().is_dir()
                || !entry.file_name().to_str().is_some_and(is_ignored_component)
        });
    for entry in walker {
        entries_scanned += 1;
        if entries_scanned > MAX_DIRECTORY_ENTRIES {
            return Err(ProjectError::Scan(format!(
                "project exceeds the {MAX_DIRECTORY_ENTRIES} directory-entry scan limit"
            )));
        }
        let entry = entry.map_err(|error| ProjectError::Scan(error.to_string()))?;
        if entry.file_type().is_symlink() || !entry.file_type().is_file() {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(&root)
            .unwrap_or(entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if lower == "go.sum" {
            let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "go.sum")?;
            inventory.manifest("go", "lockfile", &relative);
            inventory_go_sum(&mut go_checksums, &text);
            continue;
        }
        if lower == "directory.packages.props" {
            let text = bounded_text(
                entry.path(),
                MAX_PACKAGE_MANIFEST_BYTES,
                "central package file",
            )?;
            let project = parse_dotnet_project(&text, &relative)?;
            for (name, version) in project.central_versions {
                dotnet_central.insert(name, version);
            }
            inventory.manifest("dotnet", "central-packages", &relative);
            continue;
        }
        let is_requirements = (lower.starts_with("requirements")
            && (lower.ends_with(".txt") || lower.ends_with(".in")))
            || lower == "constraints.txt";
        if is_requirements {
            inventory_requirements_file(
                &root,
                entry.path(),
                &relative,
                &mut inventory,
                0,
                &mut BTreeSet::new(),
            )?;
            continue;
        }
        match lower.as_str() {
            "package.json" => {
                let text =
                    bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "package manifest")?;
                inventory_npm_manifest(&mut inventory, &relative, &text)?;
            }
            "bun.lock" => {
                let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "Bun lockfile")?;
                inventory_bun_lock(&mut inventory, &relative, &text)?;
            }
            "bun.lockb" => {
                inventory.manifest("bun", "lockfile", &relative);
                inventory.unsupported(
                    &relative,
                    "binary Bun lockfile is not parsed; use the text `bun.lock`",
                );
            }
            "package-lock.json" | "npm-shrinkwrap.json" => {
                let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "npm lockfile")?;
                inventory_npm_lock(&mut inventory, &relative, &text)?;
            }
            "yarn.lock" => {
                let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "Yarn lockfile")?;
                inventory_yarn_lock(&mut inventory, &relative, &text)?;
            }
            "pnpm-lock.yaml" => {
                let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "pnpm lockfile")?;
                inventory_pnpm_lock(&mut inventory, &relative, &text)?;
            }
            "cargo.toml" => {
                let text =
                    bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "Cargo manifest")?;
                inventory_cargo_manifest(&mut inventory, &relative, &text)?;
            }
            "cargo.lock" => {
                let text =
                    bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "Cargo lockfile")?;
                inventory_cargo_lock(&mut inventory, &relative, &text)?;
            }
            "pyproject.toml" => {
                let text = bounded_text(
                    entry.path(),
                    MAX_PACKAGE_MANIFEST_BYTES,
                    "Python project manifest",
                )?;
                inventory_python_project(&mut inventory, &relative, &text)?;
            }
            "poetry.lock" => {
                let text =
                    bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "Poetry lockfile")?;
                inventory_python_lock(&mut inventory, &relative, &text, true)?;
            }
            "uv.lock" => {
                let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "uv lockfile")?;
                inventory_python_lock(&mut inventory, &relative, &text, false)?;
            }
            "pipfile.lock" => {
                let text =
                    bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "Pipfile lockfile")?;
                inventory_pipfile_lock(&mut inventory, &relative, &text)?;
            }
            "pom.xml" => {
                let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "Maven POM")?;
                maven_poms.push((relative, text));
            }
            "build.gradle" | "build.gradle.kts" | "settings.gradle" | "settings.gradle.kts" => {
                let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "Gradle file")?;
                gradle_files.push((relative, text));
            }
            "libs.versions.toml" => {
                let text =
                    bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "Gradle catalog")?;
                gradle_catalog_files.push((relative, text));
            }
            "go.mod" => {
                let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "go.mod")?;
                inventory_go(&mut inventory, &relative, &text, &go_checksums)?;
            }
            "go.work" => {
                let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "go.work")?;
                let uses = parse_go_work(&text, &relative)?;
                inventory.manifest("go", "workspace", &relative);
                for directory in uses {
                    let directory = directory.trim_end_matches('/').trim_start_matches("./");
                    let target = if directory.is_empty() || directory == "." {
                        "go.mod".to_string()
                    } else {
                        format!("{directory}/go.mod")
                    };
                    inventory.local_edge(&relative, &target, "go.work-use");
                }
            }
            "package.swift" => {
                let text = bounded_text(
                    entry.path(),
                    MAX_PACKAGE_MANIFEST_BYTES,
                    "Swift package manifest",
                )?;
                inventory_swift_package(&mut inventory, &relative, &text)?;
            }
            "package.resolved" => {
                let text = bounded_text(
                    entry.path(),
                    MAX_PACKAGE_MANIFEST_BYTES,
                    "Swift resolved file",
                )?;
                inventory_swift_resolved(&mut inventory, &relative, &text)?;
            }
            "cmakelists.txt" => {
                let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "CMake file")?;
                inventory_cmake(&mut inventory, &relative, &text)?;
            }
            "meson.build" => {
                let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "Meson file")?;
                inventory_meson(&mut inventory, &relative, &text)?;
            }
            "pubspec.yaml" => {
                let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "Dart manifest")?;
                inventory_pubspec(&mut inventory, &relative, &text)?;
            }
            "pubspec.lock" => {
                let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "Dart lockfile")?;
                inventory_pubspec_lock(&mut inventory, &relative, &text)?;
            }
            "packages.lock.json" => {
                let text = bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, ".NET lockfile")?;
                inventory_dotnet_lock(&mut inventory, &relative, &text)?;
            }
            _ => {
                if lower.ends_with(".csproj")
                    || lower.ends_with(".fsproj")
                    || lower.ends_with(".vbproj")
                {
                    let text =
                        bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, ".NET project")?;
                    inventory_dotnet_project(&mut inventory, &relative, &text)?;
                } else if lower.ends_with(".sln") {
                    let text =
                        bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, ".NET solution")?;
                    inventory_solution(&mut inventory, &relative, &text)?;
                } else if lower.ends_with(".cmake") {
                    let text =
                        bounded_text(entry.path(), MAX_PACKAGE_MANIFEST_BYTES, "CMake module")?;
                    inventory_cmake(&mut inventory, &relative, &text)?;
                }
            }
        }
    }
    inventory_maven_tree(&mut inventory, &maven_poms)?;
    let mut gradle_catalog = GradleCatalog::default();
    for (path, text) in &gradle_catalog_files {
        let catalog = parse_gradle_catalog(text, path)?;
        for (alias, entry) in catalog.libraries {
            gradle_catalog.libraries.insert(alias, entry);
        }
    }
    for (path, text) in &gradle_files {
        inventory_gradle(&mut inventory, path, text, &gradle_catalog)?;
    }
    finalize_inventory(&root, &mut inventory, &go_checksums, &dotnet_central);
    Ok(inventory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let counter = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "universal-project-test-{}-{nonce}-{counter}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn detects_manifest_technologies_and_prunes_generated_directories() {
        let root = temp_dir();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::write(
            root.join("package.json"),
            r#"{"dependencies":{"react":"^19.0.0","example":"1"}}"#,
        )
        .unwrap();
        fs::write(root.join("src.tsx"), "export const value = 1;").unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "ignored").unwrap();

        let analysis = analyze_project(&root).unwrap();
        assert!(analysis
            .languages
            .iter()
            .any(|language| language.name == "TypeScript"));
        assert!(analysis
            .frameworks
            .iter()
            .any(|framework| framework.name == "React"));
        assert_eq!(analysis.dependencies, vec!["example", "react"]);
        assert!(analysis
            .ignored_directories
            .contains(&"node_modules".to_string()));
        assert_eq!(analysis.files_scanned, 2);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn detects_javascript_package_managers_and_manifest_framework_dependencies() {
        let root = temp_dir();
        fs::write(
            root.join("package.json"),
            r#"{
  "packageManager": "pnpm@9.0.0",
  "dependencies": {"@angular/core": "^19.0.0"},
  "peerDependencies": {"react": "^19.0.0"},
  "optionalDependencies": {"fastify": "^5.0.0"}
}"#,
        )
        .unwrap();
        fs::write(root.join("pnpm-lock.yaml"), "lockfileVersion: '9.0'\n").unwrap();

        let analysis = analyze_project(&root).unwrap();

        assert_eq!(
            analysis.dependencies,
            vec!["@angular/core", "fastify", "react"]
        );
        for framework in ["Angular", "Fastify", "React"] {
            assert!(analysis
                .frameworks
                .iter()
                .any(|technology| technology.name == framework));
        }
        assert!(analysis
            .build_tools
            .iter()
            .any(|technology| technology.name == "pnpm"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reports_malformed_project_manifests_instead_of_silently_skipping_them() {
        let root = temp_dir();
        fs::write(root.join("package.json"), r#"{"dependencies":{"react": "#).unwrap();
        let package_error = analyze_project(&root).unwrap_err().to_string();
        assert!(package_error.contains("invalid package manifest"));

        fs::remove_file(root.join("package.json")).unwrap();
        fs::write(root.join("Cargo.toml"), "[workspace\n").unwrap();
        let cargo_error = analyze_project(&root).unwrap_err().to_string();
        assert!(cargo_error.contains("invalid Cargo manifest"));

        fs::remove_file(root.join("Cargo.toml")).unwrap();
        fs::write(root.join("pyproject.toml"), "[project\n").unwrap();
        let python_error = analyze_project(&root).unwrap_err().to_string();
        assert!(python_error.contains("invalid Python project manifest"));

        fs::remove_file(root.join("pyproject.toml")).unwrap();
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "packages: { include: ['packages/*'] }\n",
        )
        .unwrap();
        let pnpm_error = analyze_project(&root).unwrap_err().to_string();
        assert!(pnpm_error.contains("unsupported packages value"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inventories_python_project_and_poetry_local_dependency_edges() {
        let root = temp_dir();
        fs::create_dir_all(root.join("packages/api")).unwrap();
        fs::create_dir_all(root.join("packages/shared")).unwrap();
        fs::write(
            root.join("packages/api/pyproject.toml"),
            "[tool.poetry]\nname=\"api\"\n\n[tool.poetry.dependencies]\npython=\"^3.11\"\nshared={ path=\"../shared\", develop=true }\n",
        )
        .unwrap();
        fs::write(
            root.join("packages/shared/pyproject.toml"),
            "[tool.poetry]\nname=\"shared\"\n",
        )
        .unwrap();

        let analysis = analyze_project(&root).unwrap();

        assert_eq!(
            analysis.local_dependency_edges,
            vec![ProjectDependencyEdge {
                source_manifest: "packages/api/pyproject.toml".to_string(),
                target_manifest: "packages/shared/pyproject.toml".to_string(),
                dependency: "shared".to_string(),
            }]
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inventories_pep621_file_dependency_edges() {
        let root = temp_dir();
        fs::create_dir_all(root.join("packages/api")).unwrap();
        fs::create_dir_all(root.join("packages/shared")).unwrap();
        fs::write(
            root.join("packages/api/pyproject.toml"),
            "[project]\nname=\"api\"\ndependencies=[\"shared @ file:../shared\"]\n",
        )
        .unwrap();
        fs::write(
            root.join("packages/shared/pyproject.toml"),
            "[project]\nname=\"shared\"\n",
        )
        .unwrap();

        let analysis = analyze_project(&root).unwrap();

        assert_eq!(
            analysis.local_dependency_edges,
            vec![ProjectDependencyEdge {
                source_manifest: "packages/api/pyproject.toml".to_string(),
                target_manifest: "packages/shared/pyproject.toml".to_string(),
                dependency: "shared".to_string(),
            }]
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inventories_python_project_and_requirements_dependencies() {
        let root = temp_dir();
        fs::write(
            root.join("pyproject.toml"),
            "[project]\ndependencies = [\"httpx>=0.27\", \"fastapi[standard]>=0.115\"]\n\n[project.optional-dependencies]\ndev = [\"pytest>=8\"]\n\n[tool.poetry.dependencies]\npython = \"^3.11\"\nalias = { package = \"actual-name\", version = \"*\" }\n",
        )
        .unwrap();
        fs::write(
            root.join("requirements.txt"),
            "click>=8\nrequests==2\n# ignored\n-e .\n",
        )
        .unwrap();

        let analysis = analyze_project(&root).unwrap();

        assert_eq!(
            analysis.dependencies,
            vec![
                "actual-name",
                "click",
                "fastapi",
                "httpx",
                "pytest",
                "requests"
            ]
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fingerprint_is_stable_and_ignores_build_outputs() {
        let root = temp_dir();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("main.rs"), "fn main() {}").unwrap();
        let first = file_fingerprint(&root).unwrap();
        assert_eq!(
            first,
            "459bece26a91fce201fb84a4c64bf241482ccda78f56eb3aeeb4b7de2c03fabe"
        );
        fs::write(root.join("target/noise"), "ignored").unwrap();
        let second = file_fingerprint(&root).unwrap();
        assert_eq!(first, second);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn compares_project_files_and_excludes_ignored_build_outputs() {
        let first = temp_dir();
        let second = temp_dir();
        fs::create_dir_all(first.join("src")).unwrap();
        fs::create_dir_all(second.join("src")).unwrap();
        fs::create_dir_all(first.join("target")).unwrap();
        fs::create_dir_all(second.join("node_modules")).unwrap();
        fs::write(first.join("src/keep.ts"), "same").unwrap();
        fs::write(second.join("src/keep.ts"), "same").unwrap();
        fs::write(first.join("src/modified.ts"), "before").unwrap();
        fs::write(second.join("src/modified.ts"), "after").unwrap();
        fs::write(first.join("src/removed.ts"), "gone").unwrap();
        fs::write(second.join("src/added.ts"), "new").unwrap();
        fs::write(first.join("target/generated.rs"), "ignored").unwrap();
        fs::write(second.join("node_modules/pkg.js"), "ignored").unwrap();

        let changes = compare_project_files(&first, &second).unwrap();

        assert_eq!(changes.added_count, 1);
        assert_eq!(changes.removed_count, 1);
        assert_eq!(changes.modified_count, 1);
        assert_eq!(changes.unchanged_count, 1);
        assert_eq!(changes.added_paths, vec!["src/added.ts"]);
        assert_eq!(changes.removed_paths, vec!["src/removed.ts"]);
        assert_eq!(changes.modified_paths, vec!["src/modified.ts"]);
        assert!(!changes.paths_truncated);

        for index in 0..101 {
            fs::write(second.join(format!("added-{index}.txt")), "new").unwrap();
        }
        let capped = compare_project_files(&first, &second).unwrap();
        assert_eq!(capped.added_count, 102);
        assert_eq!(capped.added_paths.len(), 100);
        assert!(capped.paths_truncated);

        fs::remove_dir_all(first).unwrap();
        fs::remove_dir_all(second).unwrap();
    }

    #[test]
    fn detects_cargo_and_pnpm_workspace_manifests() {
        let root = temp_dir();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/app\"]\n\n[workspace.dependencies]\nserde = \"1\"\n\n[dependencies]\nlocal_alias = { package = \"local-package\", path = \"crates/local\" }\n\n[target.'cfg(windows)'.dev-dependencies]\nwindows-sys = \"0.59\"\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("packages/app")).unwrap();
        fs::create_dir_all(root.join("packages/private")).unwrap();
        fs::write(root.join("packages/app/package.json"), r#"{"name":"app"}"#).unwrap();
        fs::write(
            root.join("packages/private/package.json"),
            r#"{"name":"private"}"#,
        )
        .unwrap();
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "packages:\n  - 'packages/*' # workspace package glob\n  - '!packages/private'\n",
        )
        .unwrap();

        let analysis = analyze_project(&root).unwrap();

        assert_eq!(
            analysis.workspace_manifests,
            vec!["Cargo.toml", "pnpm-workspace.yaml"]
        );
        assert_eq!(
            analysis.dependencies,
            vec!["local-package", "serde", "windows-sys"]
        );
        assert_eq!(
            analysis.workspace_members,
            vec!["packages/app/package.json"]
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolves_declared_cargo_workspace_members_and_exclusions() {
        let root = temp_dir();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"crates/ignored\"]\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("crates/app")).unwrap();
        fs::create_dir_all(root.join("crates/ignored")).unwrap();
        fs::create_dir_all(root.join("crates/nested/child")).unwrap();
        for manifest in [
            "crates/app/Cargo.toml",
            "crates/ignored/Cargo.toml",
            "crates/nested/child/Cargo.toml",
        ] {
            fs::write(
                root.join(manifest),
                "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
            )
            .unwrap();
        }

        let analysis = analyze_project(&root).unwrap();

        assert_eq!(analysis.workspace_members, vec!["crates/app/Cargo.toml"]);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolves_npm_workspace_globs_and_negative_patterns() {
        let root = temp_dir();
        fs::write(
            root.join("package.json"),
            r#"{"workspaces":["apps/**","!apps/private/*"]}"#,
        )
        .unwrap();
        fs::create_dir_all(root.join("apps/web")).unwrap();
        fs::create_dir_all(root.join("apps/private/admin")).unwrap();
        fs::write(root.join("apps/web/package.json"), r#"{"name":"web"}"#).unwrap();
        fs::write(
            root.join("apps/private/admin/package.json"),
            r#"{"name":"admin"}"#,
        )
        .unwrap();

        let analysis = analyze_project(&root).unwrap();

        assert_eq!(analysis.workspace_members, vec!["apps/web/package.json"]);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolves_pnpm_inline_yaml_workspace_lists() {
        let root = temp_dir();
        fs::create_dir_all(root.join("apps/web")).unwrap();
        fs::create_dir_all(root.join("apps/private")).unwrap();
        fs::write(root.join("apps/web/package.json"), r#"{"name":"web"}"#).unwrap();
        fs::write(
            root.join("apps/private/package.json"),
            r#"{"name":"private"}"#,
        )
        .unwrap();
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "packages: ['apps/*', '!apps/private']\n",
        )
        .unwrap();

        let analysis = analyze_project(&root).unwrap();

        assert_eq!(analysis.workspace_members, vec!["apps/web/package.json"]);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_workspace_patterns_that_escape_the_project_root() {
        let root = temp_dir();
        fs::write(
            root.join("package.json"),
            r#"{"workspaces":["../outside"]}"#,
        )
        .unwrap();

        let error = analyze_project(&root).unwrap_err().to_string();

        assert!(error.contains("workspace member pattern must be project-relative"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_workspace_glob_syntax_outside_the_supported_subset() {
        let root = temp_dir();
        fs::write(
            root.join("pnpm-workspace.yaml"),
            "packages:\n  - 'packages/[ab]*'\n",
        )
        .unwrap();

        let error = analyze_project(&root).unwrap_err().to_string();

        assert!(error.contains("unsupported workspace glob syntax"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn parses_typescript_and_tsx_syntax_without_semantic_claims() {
        let root = temp_dir();
        fs::write(
            root.join("valid.ts"),
            "const value: number = 1;\nfunction add(a: number, b: number): number { return a + b; }\n",
        )
        .unwrap();
        fs::write(
            root.join("broken.tsx"),
            "export function Broken() { return <div>; }\n",
        )
        .unwrap();

        let report = parse_typescript_syntax(&root).unwrap();

        assert_eq!(report.files.len(), 2);
        assert!(!report.semantic_analysis);
        assert!(!report.conversion_supported);
        assert!(report
            .files
            .iter()
            .any(|file| file.language == "typescript"));
        assert!(report.files.iter().any(|file| file.language == "tsx"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn extracts_supported_dto_shapes_and_blocks_unsupported_types() {
        let root = temp_dir();
        fs::write(
            root.join("models.ts"),
            r#"export interface User {
  id: number;
  name: string;
  active?: boolean;
  tags: string[];
  matrix: string[][];
  callback: () => void;
}"#,
        )
        .unwrap();

        let dtos = extract_typescript_dtos(&root).unwrap();

        assert_eq!(dtos.len(), 1);
        assert_eq!(dtos[0].name, "User");
        assert_eq!(dtos[0].properties[0].source_type, "number");
        assert_eq!(dtos[0].properties[3].source_type, "string[]");
        assert!(dtos[0].properties[2].optional);
        assert!(dtos[0].properties[4].unsupported.is_some());
        assert!(dtos[0].properties[5].unsupported.is_some());
        let declaration_span = dtos[0].source_span.as_ref().unwrap();
        assert_eq!(declaration_span.source_id, "models.ts");
        assert!(declaration_span.end_byte > declaration_span.start_byte);
        let property_span = dtos[0].properties[0].source_span.as_ref().unwrap();
        let type_span = dtos[0].properties[0].type_span.as_ref().unwrap();
        assert_eq!(property_span.source_id, type_span.source_id);
        assert!(type_span.end_byte > type_span.start_byte);
        let serialized = serde_json::to_value(&dtos[0]).unwrap();
        assert!(serialized.get("source_span").is_none());
        assert!(serialized["properties"][0].get("source_span").is_none());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dto_extraction_requires_exports_and_blocks_unsafe_python_shapes() {
        let root = temp_dir();
        fs::write(
            root.join("models.ts"),
            r#"interface Internal { id: string; }
export interface User {
  class: string;
  ["bad-key"]: number;
  toJSON(): string;
}"#,
        )
        .unwrap();

        let dtos = extract_typescript_dtos(&root).unwrap();

        assert_eq!(dtos.len(), 1);
        assert_eq!(dtos[0].name, "User");
        assert!(dtos[0].properties.iter().any(|property| property
            .unsupported
            .as_deref()
            .is_some_and(|message| message.contains("Python identifier"))));
        assert!(dtos[0].properties.iter().any(|property| property
            .unsupported
            .as_deref()
            .is_some_and(|message| message.contains("not a supported property"))));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dto_extraction_blocks_inheritance_generics_and_readonly_modifiers() {
        let root = temp_dir();
        fs::write(
            root.join("models.ts"),
            "export interface Base {} export interface User extends Base { readonly id: string; } export interface Generic<T> { value: string; }",
        )
        .unwrap();

        let dtos = extract_typescript_dtos(&root).unwrap();

        let user = dtos.iter().find(|dto| dto.name == "User").unwrap();
        assert!(user
            .unsupported
            .as_deref()
            .is_some_and(|message| message.contains("extends_type_clause")));
        assert!(user.properties[0]
            .unsupported
            .as_deref()
            .is_some_and(|message| message.contains("readonly")));
        let generic = dtos.iter().find(|dto| dto.name == "Generic").unwrap();
        assert!(generic
            .unsupported
            .as_deref()
            .is_some_and(|message| message.contains("type_parameters")));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dto_extraction_preserves_named_types_for_semantic_resolution() {
        let sources = vec![
            (
                "models.ts".to_string(),
                b"import type { Profile as UserProfile } from \"./types\"; export interface User { profile: UserProfile; friends: Array<UserProfile>; }".to_vec(),
            ),
            (
                "types/index.ts".to_string(),
                b"export interface Profile { name: string; }".to_vec(),
            ),
        ];

        let dtos = extract_typescript_dtos_from_sources(&sources).unwrap();

        assert_eq!(dtos.len(), 2);
        let user = dtos.iter().find(|dto| dto.name == "User").unwrap();
        assert!(user
            .properties
            .iter()
            .all(|property| property.unsupported.is_none()));
        assert_eq!(user.properties[0].source_type, "UserProfile");
        assert_eq!(user.properties[1].source_type, "Array<UserProfile>");
        assert_eq!(user.imports.len(), 1);
        assert_eq!(user.imports[0].local_name, "UserProfile");
        assert_eq!(user.imports[0].imported_name, "Profile");
        assert_eq!(
            user.imports[0].resolved_source_id.as_deref(),
            Some("types/index.ts")
        );
        assert!(serde_json::to_value(user).unwrap().get("imports").is_none());
    }

    #[test]
    fn dto_extraction_blocks_syntax_errors() {
        let root = temp_dir();
        fs::write(
            root.join("broken.ts"),
            "export interface User { id: string; name: ; }",
        )
        .unwrap();

        assert!(extract_typescript_dtos(&root).is_err());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inventories_extended_ecosystem_manifests() {
        let root = temp_dir();
        fs::create_dir_all(root.join("local/text")).unwrap();
        fs::write(root.join("local/text/go.mod"), "module golang.org/x/text\n").unwrap();
        fs::write(
            root.join("go.mod"),
            "module example.com/app\n\ngo 1.22\n\nrequire (\n\tgithub.com/stretchr/testify v1.9.0\n\tgolang.org/x/text v0.14.0 // indirect\n)\n\nreplace golang.org/x/text => ./local/text\n",
        )
        .unwrap();
        fs::write(
            root.join("go.sum"),
            "github.com/stretchr/testify v1.9.0 h1:abc=\ngithub.com/stretchr/testify v1.9.0/go.mod h1:def=\n",
        )
        .unwrap();
        fs::write(root.join("go.work"), "go 1.22\n\nuse ./local/text\n").unwrap();
        fs::create_dir_all(root.join("service")).unwrap();
        fs::write(root.join("service/pom.xml"), "<project/>").unwrap();
        fs::write(
            root.join("pom.xml"),
            r#"<?xml version="1.0"?>
<project xmlns="http://maven.apache.org/POM/4.0.0">
  <groupId>com.example</groupId>
  <artifactId>demo</artifactId>
  <version>${revision}</version>
  <properties><revision>1.2.3</revision><spring.version>6.1.0</spring.version></properties>
  <modules><module>service</module></modules>
  <dependencies>
    <dependency><groupId>org.springframework</groupId><artifactId>spring-core</artifactId><version>${spring.version}</version></dependency>
    <dependency><groupId>org.junit</groupId><artifactId>junit</artifactId><version>5.10.0</version><scope>test</scope></dependency>
  </dependencies>
</project>"#,
        )
        .unwrap();
        fs::write(
            root.join("build.gradle"),
            "rootProject.name = 'demo'\ndependencies {\n  implementation 'org.slf4j:slf4j-api:2.0.13'\n  testImplementation(\"junit:junit:4.13.2\")\n  implementation(libs.guava)\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("App.csproj"),
            r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup><TargetFramework>net8.0</TargetFramework><OutputType>Exe</OutputType></PropertyGroup>
  <ItemGroup>
    <PackageReference Include="Newtonsoft.Json" Version="13.0.3" />
    <PackageReference Include="Serilog" />
    <ProjectReference Include="Lib\Lib.csproj" />
  </ItemGroup>
</Project>"#,
        )
        .unwrap();
        fs::create_dir_all(root.join("Lib")).unwrap();
        fs::write(
            root.join("Lib/Lib.csproj"),
            "<Project><PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>",
        )
        .unwrap();
        fs::write(
            root.join("App.sln"),
            "\nProject(\"{FAE04EC0-301F-11D3-BF4B-00C04F79EFBC}\") = \"App\", \"App.csproj\", \"{11111111-1111-1111-1111-111111111111}\"\nEndProject\n",
        )
        .unwrap();
        fs::write(
            root.join("Directory.Packages.props"),
            "<Project><ItemGroup><PackageVersion Include=\"Serilog\" Version=\"3.1.1\" /></ItemGroup></Project>",
        )
        .unwrap();
        fs::write(
            root.join("Package.swift"),
            "// swift-tools-version:5.9\nimport PackageDescription\nlet package = Package(\n  name: \"Demo\",\n  dependencies: [\n    .package(url: \"https://github.com/apple/swift-argument-parser\", from: \"1.3.0\"),\n    .package(path: \"../shared\")\n  ]\n)\n",
        )
        .unwrap();
        fs::write(
            root.join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.20)\nproject(Demo LANGUAGES CXX)\nadd_subdirectory(src)\nfind_package(fmt 10 REQUIRED)\nadd_executable(demo main.cpp)\ntarget_link_libraries(demo PRIVATE fmt::fmt)\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/CMakeLists.txt"),
            "add_library(helpers helpers.cpp)\n",
        )
        .unwrap();
        fs::write(
            root.join("meson.build"),
            "project('demo', 'c')\ndependency('zlib', version: '>=1.2')\nsubdir('sub')\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(
            root.join("sub/meson.build"),
            "executable('tool', 'main.c')\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("dart_app")).unwrap();
        fs::write(
            root.join("dart_app/pubspec.yaml"),
            "name: demo_app\nversion: 1.0.0\nenvironment:\n  sdk: '>=3.0.0 <4.0.0'\ndependencies:\n  http: ^1.2.0\n  local_pkg:\n    path: ../local_pkg\nflutter:\n  uses-material-design: true\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("local_pkg")).unwrap();
        fs::write(root.join("local_pkg/pubspec.yaml"), "name: local_pkg\n").unwrap();
        fs::write(
            root.join("dart_app/pubspec.lock"),
            "packages:\n  http:\n    dependency: \"direct main\"\n    description:\n      name: http\n      url: \"https://pub.dev\"\n    source: hosted\n    version: \"1.2.2\"\n    sha256: \"abc\"\n  meta:\n    dependency: transitive\n    description:\n      name: meta\n    source: hosted\n    version: \"1.12.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("bun.lock"),
            "{\n  // comment\n  \"lockfileVersion\": 1,\n  \"workspaces\": { \"\": { \"name\": \"root\" }, \"packages/foo\": { \"name\": \"foo\" } },\n  \"packages\": { \"is-number\": [\"is-number@7.0.0\", \"\", {}, \"sha512-xyz\"], },\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("uv.lock"),
            "version = 1\n\n[[package]]\nname = \"httpx\"\nversion = \"0.27.0\"\n\n[[package]]\nname = \"anyio\"\nversion = \"4.3.0\"\n",
        )
        .unwrap();

        let inventory = analyze_manifest_inventory(&root).unwrap();
        let dependency = |ecosystem: &str, name: &str| {
            inventory
                .dependencies
                .iter()
                .find(|dependency| dependency.ecosystem == ecosystem && dependency.name == name)
                .unwrap_or_else(|| panic!("missing {ecosystem} dependency {name}"))
        };

        // go.mod + go.sum: checksums come only from the lockfile, never invented.
        let testify = dependency("go", "github.com/stretchr/testify");
        assert_eq!(testify.requirement.as_deref(), Some("v1.9.0"));
        assert_eq!(testify.checksum.as_deref(), Some("h1:abc="));
        assert_eq!(
            dependency("go", "golang.org/x/text").dependency_kind,
            "indirect"
        );
        assert!(inventory.local_edges.iter().any(|edge| {
            edge.source_manifest == "go.mod"
                && edge.target_manifest == "local/text/go.mod"
                && edge.dependency == "golang.org/x/text"
        }));
        assert!(inventory.local_edges.iter().any(|edge| {
            edge.source_manifest == "go.work" && edge.target_manifest == "local/text/go.mod"
        }));

        // Maven, Gradle.
        assert_eq!(
            dependency("maven", "org.springframework:spring-core")
                .requirement
                .as_deref(),
            Some("6.1.0")
        );
        assert_eq!(
            dependency("maven", "org.junit:junit").dependency_kind,
            "dev"
        );
        assert!(inventory
            .packages
            .iter()
            .any(|package| package.name == "com.example.demo"
                && package.version.as_deref() == Some("1.2.3")));
        assert_eq!(
            dependency("gradle", "org.slf4j:slf4j-api")
                .resolved_version
                .as_deref(),
            Some("2.0.13")
        );
        assert!(inventory
            .unsupported
            .iter()
            .any(|entry| entry.contains("libs.guava")));

        // .NET: solution/project boundaries, central package versions, target framework.
        assert_eq!(
            dependency("dotnet", "Newtonsoft.Json")
                .requirement
                .as_deref(),
            Some("13.0.3")
        );
        assert_eq!(
            dependency("dotnet", "Serilog").requirement.as_deref(),
            Some("3.1.1"),
            "Directory.Packages.props central version"
        );
        assert_eq!(
            dependency("dotnet", "Newtonsoft.Json")
                .environment
                .as_deref(),
            Some("target: net8.0")
        );
        assert!(inventory.local_edges.iter().any(|edge| {
            edge.source_manifest == "App.csproj" && edge.target_manifest == "Lib/Lib.csproj"
        }));
        assert!(inventory
            .local_edges
            .iter()
            .any(|edge| edge.source_manifest == "App.sln"));

        // Swift Package Manager.
        let swift = inventory
            .dependencies
            .iter()
            .filter(|dependency| dependency.ecosystem == "swift")
            .collect::<Vec<_>>();
        assert_eq!(swift.len(), 2);
        assert!(swift.iter().any(|dependency| dependency
            .requirement
            .as_deref()
            .is_some_and(|requirement| requirement.contains("1.3.0"))));

        // CMake / Meson.
        assert!(inventory
            .dependencies
            .iter()
            .any(|dependency| dependency.ecosystem == "cmake" && dependency.name == "fmt"));
        assert!(
            inventory
                .dependencies
                .iter()
                .any(|dependency| dependency.ecosystem == "meson"
                    && dependency.name == "zlib"
                    && dependency.requirement.as_deref() == Some(">=1.2")),
            "{:?}",
            inventory
                .dependencies
                .iter()
                .filter(|dependency| dependency.ecosystem == "meson")
                .collect::<Vec<_>>()
        );
        assert!(inventory
            .local_edges
            .iter()
            .any(|edge| edge.source_manifest == "CMakeLists.txt"
                && edge.target_manifest == "src/CMakeLists.txt"));

        // Dart/Flutter with lockfile resolution.
        let http = inventory
            .dependencies
            .iter()
            .find(|dependency| {
                dependency.ecosystem == "dart"
                    && dependency.name == "http"
                    && dependency.requirement.is_some()
            })
            .unwrap();
        assert_eq!(http.requirement.as_deref(), Some("^1.2.0"));
        assert_eq!(http.resolved_version.as_deref(), Some("1.2.2"));
        assert_eq!(http.checksum.as_deref(), Some("sha256:abc"));
        assert!(inventory.local_edges.iter().any(|edge| {
            edge.source_manifest == "dart_app/pubspec.yaml"
                && edge.target_manifest == "local_pkg/pubspec.yaml"
        }));

        // Bun workspaces + lockfile, uv lockfile.
        assert!(inventory
            .packages
            .iter()
            .any(|package| package.ecosystem == "bun" && package.name == "foo"));
        assert_eq!(
            dependency("bun", "is-number").resolved_version.as_deref(),
            Some("7.0.0")
        );
        assert_eq!(
            dependency("python", "httpx").resolved_version.as_deref(),
            Some("0.27.0")
        );

        // Deterministic, and no package manager was executed.
        assert_eq!(inventory, analyze_manifest_inventory(&root).unwrap());
        assert!(serde_json::to_string(&inventory.to_json())
            .unwrap()
            .contains("schema_version"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inventory_reports_malformed_supported_manifests() {
        let root = temp_dir();
        for (name, contents, expected) in [
            ("go.mod", "go 1.22\n", "go.mod has no `module` directive"),
            (
                "pom.xml",
                "<project><dependencies></project>",
                "does not match",
            ),
            (
                "pubspec.yaml",
                "name: x\ndependencies:\n\thttp: ^1.0\n",
                "must use spaces, not tabs",
            ),
            ("bun.lock", "{ \"packages\": [ }", "invalid Bun lockfile"),
        ] {
            fs::write(root.join(name), contents).unwrap();
            let error = analyze_manifest_inventory(&root).unwrap_err().to_string();
            assert!(
                error.contains(expected),
                "{name}: expected `{expected}` in `{error}`"
            );
            fs::remove_file(root.join(name)).unwrap();
        }

        fs::write(root.join("requirements.txt"), "-r requirements-b.txt\n").unwrap();
        fs::write(root.join("requirements-b.txt"), "-r requirements.txt\n").unwrap();
        let error = analyze_manifest_inventory(&root).unwrap_err().to_string();
        assert!(error.contains("include cycle"), "{error}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn inventory_records_dependency_kinds_and_local_cycles() {
        let root = temp_dir();
        fs::create_dir_all(root.join("packages/foo")).unwrap();
        fs::create_dir_all(root.join("packages/bar")).unwrap();
        fs::create_dir_all(root.join("crates/helper")).unwrap();
        fs::write(
            root.join("package.json"),
            r#"{"name":"root","workspaces":["packages/*"],"dependencies":{"foo":"workspace:*"}}"#,
        )
        .unwrap();
        fs::write(
            root.join("packages/foo/package.json"),
            r#"{"name":"foo","version":"1.0.0","dependencies":{"bar":"file:../bar"}}"#,
        )
        .unwrap();
        fs::write(
            root.join("packages/bar/package.json"),
            r#"{"name":"bar","version":"1.0.0","dependencies":{"foo":"file:../foo"}}"#,
        )
        .unwrap();
        fs::write(
            root.join("crates/helper/Cargo.toml"),
            "[package]\nname = \"helper\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = { version = \"1\", optional = true }\nhelper = { path = \"crates/helper\" }\n\n[target.'cfg(unix)'.dependencies]\nlibc = \"0.2\"\n",
        )
        .unwrap();

        let inventory = analyze_manifest_inventory(&root).unwrap();

        let serde = inventory
            .dependencies
            .iter()
            .find(|dependency| dependency.ecosystem == "cargo" && dependency.name == "serde")
            .unwrap();
        assert_eq!(serde.dependency_kind, "optional");
        let libc = inventory
            .dependencies
            .iter()
            .find(|dependency| dependency.ecosystem == "cargo" && dependency.name == "libc")
            .unwrap();
        assert_eq!(libc.environment.as_deref(), Some("target: cfg(unix)"));
        let workspace = inventory
            .dependencies
            .iter()
            .find(|dependency| dependency.ecosystem == "npm" && dependency.name == "foo")
            .unwrap();
        assert_eq!(workspace.source, "workspace");
        assert_eq!(
            inventory.cycles,
            vec![vec![
                "packages/bar/package.json".to_string(),
                "packages/foo/package.json".to_string(),
            ]]
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn analyze_project_detects_extended_manifest_ecosystems() {
        let root = temp_dir();
        fs::write(
            root.join("go.mod"),
            "module example.com/app\n\ngo 1.22\n\nrequire github.com/stretchr/testify v1.9.0\n",
        )
        .unwrap();
        fs::write(
            root.join("pom.xml"),
            "<project><groupId>g</groupId><artifactId>a</artifactId><dependencies><dependency><groupId>x</groupId><artifactId>junit</artifactId><version>5</version></dependency></dependencies></project>",
        )
        .unwrap();
        fs::write(
            root.join("pubspec.yaml"),
            "name: app\ndependencies:\n  http: ^1.0\nflutter:\n  uses-material-design: true\n",
        )
        .unwrap();
        fs::write(
            root.join("Package.swift"),
            "let package = Package(name: \"App\", dependencies: [.package(url: \"https://example.com/x\", from: \"1.0.0\")])\n",
        )
        .unwrap();
        fs::write(
            root.join("App.csproj"),
            "<Project><ItemGroup><PackageReference Include=\"Serilog\" Version=\"3.0\" /></ItemGroup></Project>",
        )
        .unwrap();

        let analysis = analyze_project(&root).unwrap();

        for technology in [
            ("Go", "language"),
            ("Go modules", "build-tool"),
            ("Maven", "build-tool"),
            ("Dart", "language"),
            ("Flutter", "framework"),
            ("Swift Package Manager", "build-tool"),
            (".NET", "build-tool"),
        ] {
            assert!(
                analysis
                    .languages
                    .iter()
                    .chain(analysis.frameworks.iter())
                    .chain(analysis.build_tools.iter())
                    .any(|entry| entry.name == technology.0),
                "missing technology {}",
                technology.0
            );
            let _ = technology.1;
        }
        for dependency in ["github.com/stretchr/testify", "junit", "http", "Serilog"] {
            assert!(
                analysis
                    .dependencies
                    .iter()
                    .any(|entry| entry == dependency),
                "missing dependency {dependency}"
            );
        }

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn yarn_classic_and_berry_locks_resolve_versions_and_edges() {
        let root = temp_dir();
        fs::create_dir_all(root.join("berry")).unwrap();
        fs::write(
            root.join("yarn.lock"),
            "# THIS IS AN AUTOGENERATED FILE. DO NOT EDIT THIS FILE DIRECTLY.\n# yarn lockfile v1\n\n\"@babel/code-frame@^7.0.0\":\n  version \"7.12.13\"\n  resolved \"https://registry.yarnpkg.com/@babel/code-frame/-/code-frame-7.12.13.tgz#abc\"\n  integrity sha512-abc\n  dependencies:\n    \"@babel/highlight\" \"^7.10.4\"\n\nlodash@^4.17.20:\n  version \"4.17.21\"\n  resolved \"https://registry.yarnpkg.com/lodash/-/lodash-4.17.21.tgz\"\n",
        )
        .unwrap();
        fs::write(
            root.join("berry/yarn.lock"),
            "__metadata:\n  version: 6\n  cacheKey: 8\n\n\"left-pad@npm:^1.3.0\":\n  version: 1.3.0\n  resolution: \"left-pad@npm:1.3.0\"\n  checksum: \"sha512-xyz\"\n  languageName: node\n  linkType: hard\n  dependencies:\n    \"is-number\": \"npm:^7.0.0\"\n\n\"workspace@workspace:.\":\n  version: 0.0.0-use.local\n  resolution: \"workspace@workspace:.\"\n  linkType: soft\n",
        )
        .unwrap();

        let inventory = analyze_manifest_inventory(&root).unwrap();

        let code_frame = inventory
            .dependencies
            .iter()
            .find(|dependency| dependency.name == "@babel/code-frame")
            .unwrap();
        assert_eq!(code_frame.ecosystem, "npm");
        assert_eq!(code_frame.source, "lockfile");
        assert_eq!(code_frame.resolved_version.as_deref(), Some("7.12.13"));
        assert_eq!(code_frame.checksum.as_deref(), Some("sha512-abc"));
        assert!(inventory.dependency_edges.iter().any(|edge| {
            edge.from == "npm:@babel/code-frame@7.12.13" && edge.to == "npm:@babel/highlight"
        }));
        let lodash = inventory
            .dependencies
            .iter()
            .find(|dependency| dependency.name == "lodash")
            .unwrap();
        assert_eq!(lodash.resolved_version.as_deref(), Some("4.17.21"));

        let left_pad = inventory
            .dependencies
            .iter()
            .find(|dependency| dependency.name == "left-pad")
            .unwrap();
        assert_eq!(left_pad.resolved_version.as_deref(), Some("1.3.0"));
        assert_eq!(left_pad.checksum.as_deref(), Some("sha512-xyz"));
        assert!(inventory
            .dependencies
            .iter()
            .any(|dependency| dependency.name == "workspace" && dependency.source == "workspace"));
        assert!(inventory
            .manifests
            .iter()
            .any(|record| record.ecosystem == "yarn" && record.path == "berry/yarn.lock"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pnpm_lock_resolves_importers_packages_and_snapshots() {
        let root = temp_dir();
        fs::write(
            root.join("pnpm-lock.yaml"),
            "lockfileVersion: '9.0'\n\nimporters:\n  .:\n    dependencies:\n      react:\n        specifier: ^18.2.0\n        version: 18.2.0\n    devDependencies:\n      typescript:\n        specifier: ^5.0.0\n        version: 5.4.0\n\npackages:\n  react@18.2.0:\n    resolution: {integrity: sha512-react}\n    deprecated: use 18.3 instead\n  typescript@5.4.0:\n    resolution: {integrity: sha512-ts}\n\nsnapshots:\n  react@18.2.0:\n    dependencies:\n      loose-envify: 1.4.0\n",
        )
        .unwrap();

        let inventory = analyze_manifest_inventory(&root).unwrap();

        let react = inventory
            .dependencies
            .iter()
            .find(|dependency| {
                dependency.name == "react" && dependency.requirement.as_deref() == Some("^18.2.0")
            })
            .unwrap();
        assert_eq!(react.resolved_version.as_deref(), Some("18.2.0"));
        assert_eq!(react.dependency_kind, "runtime");
        let react_package = inventory
            .dependencies
            .iter()
            .find(|dependency| dependency.name == "react" && dependency.source == "lockfile")
            .unwrap();
        assert_eq!(react_package.checksum.as_deref(), Some("sha512-react"));
        assert_eq!(
            react_package.advisory.as_deref(),
            Some("deprecated: use 18.3 instead")
        );
        assert!(inventory
            .dependency_edges
            .iter()
            .any(|edge| { edge.from == "npm:react@18.2.0" && edge.to == "npm:loose-envify" }));
        assert!(inventory.dependencies.iter().any(
            |dependency| dependency.name == "typescript" && dependency.dependency_kind == "dev"
        ));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pnpm_v5_keys_parse_and_malformed_locks_report_precisely() {
        let root = temp_dir();
        fs::write(
            root.join("pnpm-lock.yaml"),
            "lockfileVersion: 5.4\ndependencies:\n  lodash: 4.17.21\npackages:\n  /lodash/4.17.21:\n    resolution: {integrity: sha1-lodash}\n  /@scope/pkg/1.0.0:\n    resolution: {integrity: sha1-scope}\n  /react-dom/18.2.0_react@18.2.0:\n    resolution: {integrity: sha1-dom}\n",
        )
        .unwrap();

        let inventory = analyze_manifest_inventory(&root).unwrap();
        let version = |name: &str| {
            inventory
                .dependencies
                .iter()
                .find(|dependency| dependency.name == name)
                .and_then(|dependency| dependency.resolved_version.clone())
        };
        assert_eq!(version("lodash").as_deref(), Some("4.17.21"));
        assert_eq!(version("@scope/pkg").as_deref(), Some("1.0.0"));
        assert_eq!(version("react-dom").as_deref(), Some("18.2.0"));

        fs::remove_file(root.join("pnpm-lock.yaml")).unwrap();
        fs::write(
            root.join("pnpm-lock.yaml"),
            "packages:\n  react@18.2.0:\n    resolution: ok\n",
        )
        .unwrap();
        let inventory = analyze_manifest_inventory(&root).unwrap();
        assert!(inventory
            .unsupported
            .iter()
            .any(|entry| entry.contains("pnpm lockfile has no")));

        fs::remove_file(root.join("pnpm-lock.yaml")).unwrap();
        fs::write(
            root.join("pnpm-lock.yaml"),
            "lockfileVersion: '9.0'\npackages:\n  react@18.2.0:\n    resolution: {integrity: sha512-a}\n  react@18.2.0:\n    resolution: {integrity: sha512-b}\n",
        )
        .unwrap();
        let error = analyze_manifest_inventory(&root).unwrap_err().to_string();
        assert!(error.contains("duplicate YAML key"), "{error}");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn maven_parent_management_profiles_and_imported_boms_merge() {
        let root = temp_dir();
        for directory in ["service", "bom", "standalone"] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        fs::write(
            root.join("pom.xml"),
            r#"<project>
  <groupId>com.example</groupId><artifactId>parent</artifactId><version>1.0.0</version>
  <packaging>pom</packaging>
  <properties><lib.version>2.1.0</lib.version></properties>
  <dependencyManagement><dependencies>
    <dependency><groupId>com.example</groupId><artifactId>lib</artifactId><version>${lib.version}</version></dependency>
    <dependency><groupId>com.example</groupId><artifactId>bom</artifactId><version>1.0.0</version><type>pom</type><scope>import</scope></dependency>
  </dependencies></dependencyManagement>
  <profiles>
    <profile>
      <id>default-extras</id>
      <activation><activeByDefault>true</activeByDefault></activation>
      <properties><logging.version>2.0.13</logging.version></properties>
      <dependencies>
        <dependency><groupId>org.slf4j</groupId><artifactId>slf4j-api</artifactId><version>${logging.version}</version></dependency>
      </dependencies>
    </profile>
    <profile>
      <id>jdk21</id>
      <activation><jdk>21</jdk></activation>
      <dependencies>
        <dependency><groupId>com.hidden</groupId><artifactId>hidden</artifactId><version>1.0</version></dependency>
      </dependencies>
    </profile>
  </profiles>
</project>"#,
        )
        .unwrap();
        fs::write(
            root.join("bom/pom.xml"),
            r#"<project>
  <groupId>com.example</groupId><artifactId>bom</artifactId><version>1.0.0</version><packaging>pom</packaging>
  <dependencyManagement><dependencies>
    <dependency><groupId>com.imported</groupId><artifactId>thing</artifactId><version>9.9.9</version></dependency>
  </dependencies></dependencyManagement>
</project>"#,
        )
        .unwrap();
        fs::write(
            root.join("service/pom.xml"),
            r#"<project>
  <parent><groupId>com.example</groupId><artifactId>parent</artifactId><version>1.0.0</version><relativePath>../pom.xml</relativePath></parent>
  <artifactId>service</artifactId>
  <dependencies>
    <dependency><groupId>com.example</groupId><artifactId>lib</artifactId></dependency>
    <dependency><groupId>com.imported</groupId><artifactId>thing</artifactId></dependency>
    <dependency><groupId>com.unmanaged</groupId><artifactId>orphan</artifactId><version>${missing.property}</version></dependency>
  </dependencies>
</project>"#,
        )
        .unwrap();
        fs::write(
            root.join("standalone/pom.xml"),
            r#"<project><parent><groupId>org.external</groupId><artifactId>external</artifactId><version>2.0.0</version></parent><artifactId>standalone</artifactId></project>"#,
        )
        .unwrap();

        let inventory = analyze_manifest_inventory(&root).unwrap();
        let maven = |name: &str| {
            inventory
                .dependencies
                .iter()
                .find(|dependency| dependency.ecosystem == "maven" && dependency.name == name)
                .unwrap_or_else(|| panic!("missing maven dependency {name}"))
        };

        assert_eq!(
            maven("com.example:lib").requirement.as_deref(),
            Some("2.1.0")
        );
        assert_eq!(
            maven("com.imported:thing").requirement.as_deref(),
            Some("9.9.9"),
            "imported BOM management"
        );
        assert_eq!(
            maven("org.slf4j:slf4j-api").requirement.as_deref(),
            Some("2.0.13"),
            "active-by-default profile dependency"
        );
        assert!(maven("com.unmanaged:orphan")
            .requirement
            .as_deref()
            .is_some_and(|requirement| requirement.contains("${missing.property}")));
        assert!(inventory.unsupported.iter().any(|entry| entry
            .contains("Maven profile `jdk21` is not active by default (activation: jdk)")));
        assert!(inventory
            .unsupported
            .iter()
            .any(|entry| entry
                .contains("parent POM org.external:external:2.0.0 is not in the project")));
        assert!(inventory
            .unsupported
            .iter()
            .any(|entry| entry.contains("version of `com.unmanaged:orphan` stays unresolved")));
        assert!(inventory
            .packages
            .iter()
            .any(|package| package.name == "com.example.parent"
                && package.version.as_deref() == Some("1.0.0")));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gradle_version_catalog_resolves_aliases() {
        let root = temp_dir();
        fs::create_dir_all(root.join("gradle")).unwrap();
        fs::write(
            root.join("gradle/libs.versions.toml"),
            "[versions]\nguava = \"33.0.0-jre\"\n\n[libraries]\nguava = { module = \"com.google.guava:guava\", version.ref = \"guava\" }\nslf4j = \"org.slf4j:slf4j-api:2.0.13\"\nno-version = { module = \"com.example:no-version\" }\n",
        )
        .unwrap();
        fs::write(
            root.join("build.gradle"),
            "dependencies {\n  implementation(libs.guava)\n  implementation(libs.slf4j)\n  implementation(libs.no.version)\n  implementation(libs.missing)\n}\n",
        )
        .unwrap();

        let inventory = analyze_manifest_inventory(&root).unwrap();
        let gradle = |name: &str| {
            inventory
                .dependencies
                .iter()
                .find(|dependency| dependency.ecosystem == "gradle" && dependency.name == name)
                .unwrap_or_else(|| panic!("missing gradle dependency {name}"))
        };
        assert_eq!(
            gradle("com.google.guava:guava").resolved_version.as_deref(),
            Some("33.0.0-jre")
        );
        assert_eq!(
            gradle("org.slf4j:slf4j-api").resolved_version.as_deref(),
            Some("2.0.13")
        );
        assert_eq!(gradle("com.example:no-version").requirement, None);
        assert!(inventory
            .unsupported
            .iter()
            .any(|entry| entry.contains("version of `com.example:no-version` is not declared")));
        assert!(inventory
            .unsupported
            .iter()
            .any(|entry| entry.contains("libs.missing")));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bun_lockb_is_explicitly_unsupported_and_lock_metadata_feeds_license_advisory() {
        let root = temp_dir();
        fs::write(root.join("bun.lockb"), [0u8, 1, 2, 3, 255, 254]).unwrap();
        fs::write(
            root.join("package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{"node_modules/left-pad":{"version":"1.3.0","integrity":"sha512-a","license":"MIT","deprecated":"use left-pad2"}}}"#,
        )
        .unwrap();
        fs::write(
            root.join("poetry.lock"),
            "[[package]]\nname = \"requests\"\nversion = \"2.31.0\"\nyanked = true\nlicense = \"Apache-2.0\"\n\n[metadata]\nlock-version = \"2.0\"\n",
        )
        .unwrap();

        let inventory = analyze_manifest_inventory(&root).unwrap();

        assert!(inventory
            .unsupported
            .iter()
            .any(|entry| entry
                .contains("binary Bun lockfile is not parsed; use the text `bun.lock`")));
        let left_pad = inventory
            .dependencies
            .iter()
            .find(|dependency| dependency.ecosystem == "npm" && dependency.name == "left-pad")
            .unwrap();
        assert_eq!(left_pad.license.as_deref(), Some("MIT"));
        assert_eq!(
            left_pad.advisory.as_deref(),
            Some("deprecated: use left-pad2")
        );
        let requests = inventory
            .dependencies
            .iter()
            .find(|dependency| dependency.ecosystem == "python" && dependency.name == "requests")
            .unwrap();
        assert_eq!(requests.license.as_deref(), Some("Apache-2.0"));
        assert_eq!(requests.advisory.as_deref(), Some("yanked"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn manifest_path_normalization_never_aliases_an_escaped_parent() {
        assert_eq!(normalize_manifest_path("service", "../pom.xml"), "pom.xml");
        assert_eq!(
            normalize_manifest_path("service/sub", "../../pom.xml"),
            "pom.xml"
        );
        assert_eq!(
            normalize_manifest_path("service", "../../pom.xml"),
            "../pom.xml"
        );
        assert_eq!(normalize_manifest_path("", "./a/./b/../c"), "a/c");
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(256))]

        /// The bounded YAML subset parser reads untrusted lockfile text, so it
        /// must never panic on arbitrary input.
        #[test]
        fn yaml_subset_parser_never_panics(text in proptest::arbitrary::any::<String>()) {
            let _ = parse_yaml_subset(&text, "proptest");
        }

        /// A flat mapping rendered as YAML parses back to exactly its entries.
        #[test]
        fn yaml_subset_parses_flat_mappings_round_trip(
            entries in proptest::collection::btree_map(
                "[a-z][a-z0-9_]{0,8}",
                "[A-Za-z0-9_.-]{0,16}",
                0..12
            )
        ) {
            let text = entries
                .iter()
                .map(|(key, value)| format!("{key}: {value}\n"))
                .collect::<String>();
            let parsed = parse_yaml_subset(&text, "proptest").unwrap();
            let mapping = parsed.as_mapping().unwrap();
            let expected = entries
                .iter()
                .map(|(key, value)| (key.clone(), YamlValue::Scalar(value.clone())))
                .collect::<BTreeMap<_, _>>();
            assert_eq!(mapping, &expected);
        }

        /// Indentation beyond the documented bound is rejected instead of
        /// overflowing the stack.
        #[test]
        fn yaml_subset_depth_is_bounded(depth in 0usize..200) {
            let mut text = String::new();
            for level in 0..depth {
                text.push_str(&"  ".repeat(level));
                text.push_str(&format!("k{level}:\n"));
            }
            text.push_str(&"  ".repeat(depth));
            text.push_str("leaf: value\n");
            let parsed = parse_yaml_subset(&text, "proptest");
            if depth > MAX_YAML_DEPTH {
                assert!(parsed.is_err(), "depth {depth} was accepted");
            } else {
                assert!(parsed.is_ok(), "depth {depth} failed: {parsed:?}");
            }
        }
    }
}
