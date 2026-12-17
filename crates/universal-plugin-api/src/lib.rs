use serde::{ser::SerializeStruct, Serialize, Serializer};
use std::fmt;

pub const PLUGIN_API_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginManifest {
    pub id: String,
    pub version: String,
    pub api_version: u32,
    pub kind: PluginKind,
    pub source: Option<String>,
    pub target: Option<String>,
    pub language_or_framework_versions: Vec<String>,
    pub capabilities: Vec<String>,
    pub license: String,
    pub trust: PluginTrust,
    pub dependencies: Vec<String>,
    pub toolchain_requirements: Vec<String>,
    pub conformance_suite: Vec<String>,
}

impl Serialize for PluginManifest {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("PluginManifest", 13)?;
        state.serialize_field("id", &self.id)?;
        state.serialize_field("version", &self.version)?;
        state.serialize_field("api_version", &self.api_version)?;
        state.serialize_field("kind", &self.kind)?;
        state.serialize_field("source", &self.source)?;
        state.serialize_field("target", &self.target)?;
        state.serialize_field(
            "language_or_framework_versions",
            &self.language_or_framework_versions,
        )?;
        state.serialize_field("capabilities", &self.capabilities)?;
        state.serialize_field("license", &self.license)?;
        state.serialize_field("trust", &self.trust)?;
        state.serialize_field("dependencies", &self.dependencies)?;
        state.serialize_field("toolchain_requirements", &self.toolchain_requirements)?;
        state.serialize_field("conformance_suite", &self.conformance_suite)?;
        state.end()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginKind {
    LanguageFrontend,
    FrameworkFrontend,
    TargetBackend,
    DependencyMapper,
    BuildProvider,
    FormatterProvider,
}

impl Serialize for PluginKind {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(match self {
            Self::LanguageFrontend => "language_frontend",
            Self::FrameworkFrontend => "framework_frontend",
            Self::TargetBackend => "target_backend",
            Self::DependencyMapper => "dependency_mapper",
            Self::BuildProvider => "build_provider",
            Self::FormatterProvider => "formatter_provider",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginTrust {
    BuiltIn,
    ThirdParty,
}

impl Serialize for PluginTrust {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(match self {
            Self::BuiltIn => "built_in",
            Self::ThirdParty => "third_party",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginError {
    InvalidInput(String),
    Unsupported(String),
    Failed(String),
}

impl fmt::Display for PluginError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => write!(formatter, "invalid plugin input: {message}"),
            Self::Unsupported(message) => write!(formatter, "unsupported by plugin: {message}"),
            Self::Failed(message) => write!(formatter, "plugin failed: {message}"),
        }
    }
}

impl std::error::Error for PluginError {}

pub fn validate_manifest(manifest: &PluginManifest) -> Result<(), PluginError> {
    let valid_id = !manifest.id.is_empty()
        && manifest
            .id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if !valid_id {
        return Err(PluginError::InvalidInput(
            "plugin id must contain lowercase ASCII letters, digits, or hyphens".to_string(),
        ));
    }
    if manifest.version.trim().is_empty() {
        return Err(PluginError::InvalidInput(
            "plugin version must not be empty".to_string(),
        ));
    }
    if manifest.api_version != PLUGIN_API_VERSION {
        return Err(PluginError::Unsupported(format!(
            "plugin API version {} does not match supported version {}",
            manifest.api_version, PLUGIN_API_VERSION
        )));
    }
    for (field, value) in [
        ("license", manifest.license.as_str()),
        (
            "capability",
            manifest.capabilities.first().map_or("", String::as_str),
        ),
        (
            "conformance suite",
            manifest
                .conformance_suite
                .first()
                .map_or("", String::as_str),
        ),
    ] {
        if value.trim().is_empty() {
            return Err(PluginError::InvalidInput(format!(
                "{field} metadata must not be empty"
            )));
        }
    }
    if manifest
        .language_or_framework_versions
        .iter()
        .chain(manifest.capabilities.iter())
        .chain(manifest.dependencies.iter())
        .chain(manifest.toolchain_requirements.iter())
        .chain(manifest.conformance_suite.iter())
        .any(|value| value.trim().is_empty())
    {
        return Err(PluginError::InvalidInput(
            "manifest lists must not contain empty entries".to_string(),
        ));
    }
    if manifest.language_or_framework_versions.is_empty() {
        return Err(PluginError::InvalidInput(
            "at least one supported language or framework version is required".to_string(),
        ));
    }
    if manifest
        .source
        .as_ref()
        .is_some_and(|value| value.trim().is_empty())
        || manifest
            .target
            .as_ref()
            .is_some_and(|value| value.trim().is_empty())
    {
        return Err(PluginError::InvalidInput(
            "source and target identifiers must not be empty when present".to_string(),
        ));
    }
    let has_source = manifest.source.is_some();
    let has_target = manifest.target.is_some();
    if match manifest.kind {
        PluginKind::LanguageFrontend | PluginKind::FrameworkFrontend => !has_source,
        PluginKind::TargetBackend => !has_target,
        PluginKind::DependencyMapper => !has_source || !has_target,
        PluginKind::BuildProvider | PluginKind::FormatterProvider => false,
    } {
        return Err(PluginError::InvalidInput(
            "plugin kind requires source and/or target identifiers in its manifest".to_string(),
        ));
    }
    Ok(())
}

pub trait Plugin: Send + Sync {
    fn manifest(&self) -> &PluginManifest;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    pub path: String,
    pub contents: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSnapshot {
    pub files: Vec<SourceFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFile {
    pub relative_path: String,
    pub contents: String,
}

impl GeneratedFile {
    pub fn validate_path(&self) -> Result<(), PluginError> {
        validate_relative_path(&self.relative_path, false)
    }
}

pub fn validate_generated_files(files: &[GeneratedFile]) -> Result<(), PluginError> {
    let mut paths = std::collections::BTreeSet::new();
    for file in files {
        file.validate_path()?;
        if !paths.insert(file.relative_path.to_lowercase()) {
            return Err(PluginError::InvalidInput(format!(
                "generated output paths collide on a case-insensitive filesystem: {:?}",
                file.relative_path
            )));
        }
    }
    Ok(())
}

fn validate_relative_path(path: &str, allow_current_directory: bool) -> Result<(), PluginError> {
    let valid_current_directory = allow_current_directory && path == ".";
    if path.is_empty()
        || path.starts_with(['/', '\\'])
        || path.contains(':')
        || path.contains('\0')
        || (!valid_current_directory
            && path
                .split(['/', '\\'])
                .any(|part| part.is_empty() || part == "." || part == ".."))
    {
        return Err(PluginError::InvalidInput(format!(
            "path is not a safe relative path: {path:?}"
        )));
    }
    Ok(())
}

impl SourceFile {
    pub fn validate_path(&self) -> Result<(), PluginError> {
        validate_relative_path(&self.path, false)
    }
}

pub fn validate_project_snapshot(snapshot: &ProjectSnapshot) -> Result<(), PluginError> {
    let mut paths = std::collections::BTreeSet::new();
    for file in &snapshot.files {
        file.validate_path()?;
        if !paths.insert(file.path.to_lowercase()) {
            return Err(PluginError::InvalidInput(format!(
                "project snapshot paths collide on a case-insensitive filesystem: {:?}",
                file.path
            )));
        }
    }
    Ok(())
}

pub trait LanguageFrontend: Plugin {
    type Ir: Send + Sync;

    fn parse(&self, project: &ProjectSnapshot) -> Result<Self::Ir, PluginError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameworkDetection {
    pub framework: String,
    pub evidence: Vec<String>,
}

pub trait FrameworkFrontend: Plugin {
    fn detect(&self, project: &ProjectSnapshot) -> Result<Vec<FrameworkDetection>, PluginError>;
}

pub trait TargetBackend<I: ?Sized>: Plugin {
    fn generate(&self, ir: &I) -> Result<Vec<GeneratedFile>, PluginError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    pub name: String,
    pub version_requirement: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencyResolution {
    Direct { target: Dependency },
    Adapter { target: Dependency, adapter: String },
    Manual { explanation: String },
    Unsupported { explanation: String },
}

pub trait DependencyMapper: Plugin {
    fn map(&self, source: &Dependency) -> Result<DependencyResolution, PluginError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandPurpose {
    Build,
    Test,
    Format,
}

impl Serialize for CommandPurpose {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(match self {
            Self::Build => "build",
            Self::Test => "test",
            Self::Format => "format",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandPlan {
    pub purpose: CommandPurpose,
    pub executable: String,
    pub arguments: Vec<String>,
    pub working_directory: String,
}

impl CommandPlan {
    pub fn validate(&self) -> Result<(), PluginError> {
        if self.executable.trim().is_empty()
            || self.executable.contains('\0')
            || self
                .arguments
                .iter()
                .any(|argument| argument.contains('\0'))
        {
            return Err(PluginError::InvalidInput(
                "command plan contains an empty executable or NUL byte".to_string(),
            ));
        }
        validate_relative_path(&self.working_directory, true)
    }
}

pub trait BuildProvider: Plugin {
    fn plan_commands(&self, project: &ProjectSnapshot) -> Result<Vec<CommandPlan>, PluginError>;
}

pub trait FormatterProvider: Plugin {
    fn plan_format(&self, generated_paths: &[String]) -> Result<Vec<CommandPlan>, PluginError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_manifest() -> PluginManifest {
        PluginManifest {
            id: "example-frontend".to_string(),
            version: "0.1.0".to_string(),
            api_version: PLUGIN_API_VERSION,
            kind: PluginKind::LanguageFrontend,
            source: Some("example".to_string()),
            target: None,
            language_or_framework_versions: vec!["1.x".to_string()],
            capabilities: vec!["parse-example".to_string()],
            license: "MIT".to_string(),
            trust: PluginTrust::ThirdParty,
            dependencies: Vec::new(),
            toolchain_requirements: Vec::new(),
            conformance_suite: vec!["parses-valid-input".to_string()],
        }
    }

    #[test]
    fn validates_plugin_manifest_and_api_compatibility() {
        let manifest = valid_manifest();
        assert!(validate_manifest(&manifest).is_ok());
        let serialized = serde_json::to_value(&manifest).unwrap();
        assert_eq!(serialized["kind"], "language_frontend");
        assert_eq!(serialized["trust"], "third_party");
        assert_eq!(serialized["api_version"], PLUGIN_API_VERSION);

        let mut invalid = valid_manifest();
        invalid.api_version += 1;
        assert!(matches!(
            validate_manifest(&invalid),
            Err(PluginError::Unsupported(_))
        ));

        let mut invalid = valid_manifest();
        invalid.id = "../unsafe".to_string();
        assert!(matches!(
            validate_manifest(&invalid),
            Err(PluginError::InvalidInput(_))
        ));
    }

    #[test]
    fn rejects_unsafe_generated_paths() {
        for path in [
            "",
            "../escape.py",
            "nested/../../escape.py",
            "C:\\temp\\file.py",
        ] {
            let file = GeneratedFile {
                relative_path: path.to_string(),
                contents: String::new(),
            };
            assert!(file.validate_path().is_err(), "accepted {path:?}");
        }

        GeneratedFile {
            relative_path: "backend/models.py".to_string(),
            contents: String::new(),
        }
        .validate_path()
        .unwrap();

        assert!(validate_generated_files(&[
            GeneratedFile {
                relative_path: "Backend/Models.py".to_string(),
                contents: String::new(),
            },
            GeneratedFile {
                relative_path: "backend/models.py".to_string(),
                contents: String::new(),
            },
        ])
        .is_err());
    }

    #[test]
    fn validates_snapshot_paths_and_case_insensitive_collisions() {
        let valid = ProjectSnapshot {
            files: vec![
                SourceFile {
                    path: "src/models.ts".to_string(),
                    contents: String::new(),
                },
                SourceFile {
                    path: "README.md".to_string(),
                    contents: String::new(),
                },
            ],
        };
        assert!(validate_project_snapshot(&valid).is_ok());

        for files in [
            vec![SourceFile {
                path: "../outside.ts".to_string(),
                contents: String::new(),
            }],
            vec![
                SourceFile {
                    path: "src/models.ts".to_string(),
                    contents: String::new(),
                },
                SourceFile {
                    path: "SRC/MODELS.TS".to_string(),
                    contents: String::new(),
                },
            ],
        ] {
            assert!(validate_project_snapshot(&ProjectSnapshot { files }).is_err());
        }
    }

    #[test]
    fn validates_command_plan_without_executing_it() {
        let valid = CommandPlan {
            purpose: CommandPurpose::Build,
            executable: "compiler".to_string(),
            arguments: vec!["--check".to_string()],
            working_directory: ".".to_string(),
        };
        assert!(valid.validate().is_ok());

        let invalid = CommandPlan {
            working_directory: "../outside".to_string(),
            ..valid
        };
        assert!(invalid.validate().is_err());
    }
}
