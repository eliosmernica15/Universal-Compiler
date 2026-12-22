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

mod go_semantic;
mod javascript_jsdoc;
pub use go_semantic::{extract_go_semantic_ir, read_go_sources};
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

/// Source language detected from the files present in a project directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceLanguage {
    TypeScript,
    Python,
    Go,
}

impl SourceLanguage {
    pub fn id(self) -> &'static str {
        match self {
            Self::TypeScript => "typescript",
            Self::Python => "python",
            Self::Go => "go",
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
    let present = [
        (SourceLanguage::TypeScript, typescript),
        (SourceLanguage::Python, python),
        (SourceLanguage::Go, go),
    ]
    .into_iter()
    .filter(|(_, sources)| !sources.is_empty())
    .collect::<Vec<_>>();
    let mut present = present;
    match present.len() {
        0 => Err(ProjectError::Scan(
            "no TypeScript, Python or Go source files were found".to_string(),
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
                "requirements.txt" => {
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
                        evidence: vec![evidence(rel, "manifest", "requirements.txt", 90)],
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
        const KEYWORDS: &[&str] = &[
            "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
            "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global",
            "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise",
            "return", "try", "while", "with", "yield",
        ];
        let mut chars = name.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        (first == '_' || first.is_ascii_alphabetic())
            && chars.all(|character| character == '_' || character.is_ascii_alphanumeric())
            && !KEYWORDS.contains(&name)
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
}
