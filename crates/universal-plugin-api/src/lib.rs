use serde::de::{Error as DeError, MapAccess, Visitor};
use serde::{ser::SerializeStruct, Deserialize, Deserializer, Serialize, Serializer};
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
    Validator,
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
            Self::Validator => "validator",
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

/// Algorithm identifier of the only supported bundle signature: Ed25519
/// (RFC 8032).
pub const PLUGIN_SIGNATURE_ALGORITHM: &str = "ed25519";
/// Hex length of a plugin key id (SHA-256 of the raw public key).
pub const PLUGIN_KEY_ID_HEX_LENGTH: usize = 64;
/// Hex length of a raw Ed25519 public key (32 bytes).
pub const PLUGIN_PUBLIC_KEY_HEX_LENGTH: usize = 64;
/// Hex length of a raw Ed25519 signature (64 bytes).
pub const PLUGIN_SIGNATURE_HEX_LENGTH: usize = 128;

/// Detached Ed25519 signature over a plugin bundle's signing digest.
///
/// `key_id` is the lowercase hex SHA-256 of the 32-byte `public_key`, so a
/// publisher key can be named in policy without repeating the whole key. A
/// signature proves possession of the private key; it only proves publisher
/// authenticity when the verifier already trusts `public_key`. It is not a
/// substitute for a bundle digest: the digest detects substitution of the
/// signed bytes, the signature identifies who approved them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSignature {
    pub algorithm: String,
    pub key_id: String,
    pub public_key: String,
    pub signature: String,
}

impl PluginSignature {
    /// Check the algorithm and the exact lowercase-hex encoding of every
    /// field. This does not verify the signature or that the key is trusted.
    pub fn validate_format(&self) -> Result<(), PluginError> {
        if self.algorithm != PLUGIN_SIGNATURE_ALGORITHM {
            return Err(PluginError::Unsupported(format!(
                "signature algorithm `{}` is not supported (expected `{PLUGIN_SIGNATURE_ALGORITHM}`)",
                self.algorithm
            )));
        }
        for (field, value, expected) in [
            ("key_id", self.key_id.as_str(), PLUGIN_KEY_ID_HEX_LENGTH),
            (
                "public_key",
                self.public_key.as_str(),
                PLUGIN_PUBLIC_KEY_HEX_LENGTH,
            ),
            (
                "signature",
                self.signature.as_str(),
                PLUGIN_SIGNATURE_HEX_LENGTH,
            ),
        ] {
            if value.len() != expected || !is_lowercase_hex(value) {
                return Err(PluginError::InvalidInput(format!(
                    "signature {field} must be {expected} lowercase hex characters"
                )));
            }
        }
        Ok(())
    }
}

fn is_lowercase_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl Serialize for PluginSignature {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("PluginSignature", 4)?;
        state.serialize_field("algorithm", &self.algorithm)?;
        state.serialize_field("key_id", &self.key_id)?;
        state.serialize_field("public_key", &self.public_key)?;
        state.serialize_field("signature", &self.signature)?;
        state.end()
    }
}

impl<'de> Deserialize<'de> for PluginSignature {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct SignatureVisitor;

        const FIELDS: &[&str] = &["algorithm", "key_id", "public_key", "signature"];

        impl<'de> Visitor<'de> for SignatureVisitor {
            type Value = PluginSignature;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a plugin signature object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<PluginSignature, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut algorithm: Option<String> = None;
                let mut key_id: Option<String> = None;
                let mut public_key: Option<String> = None;
                let mut signature: Option<String> = None;
                while let Some(field) = map.next_key::<String>()? {
                    match field.as_str() {
                        "algorithm" => {
                            if algorithm.is_some() {
                                return Err(A::Error::duplicate_field("algorithm"));
                            }
                            algorithm = Some(map.next_value()?);
                        }
                        "key_id" => {
                            if key_id.is_some() {
                                return Err(A::Error::duplicate_field("key_id"));
                            }
                            key_id = Some(map.next_value()?);
                        }
                        "public_key" => {
                            if public_key.is_some() {
                                return Err(A::Error::duplicate_field("public_key"));
                            }
                            public_key = Some(map.next_value()?);
                        }
                        "signature" => {
                            if signature.is_some() {
                                return Err(A::Error::duplicate_field("signature"));
                            }
                            signature = Some(map.next_value()?);
                        }
                        other => return Err(A::Error::unknown_field(other, FIELDS)),
                    }
                }
                Ok(PluginSignature {
                    algorithm: algorithm.ok_or_else(|| A::Error::missing_field("algorithm"))?,
                    key_id: key_id.ok_or_else(|| A::Error::missing_field("key_id"))?,
                    public_key: public_key.ok_or_else(|| A::Error::missing_field("public_key"))?,
                    signature: signature.ok_or_else(|| A::Error::missing_field("signature"))?,
                })
            }
        }

        deserializer.deserialize_struct("PluginSignature", FIELDS, SignatureVisitor)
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
        && manifest.id.len() <= 128
        && manifest
            .id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if !valid_id {
        return Err(PluginError::InvalidInput(
            "plugin id must be at most 128 lowercase ASCII letters, digits, or hyphens".to_string(),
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
        PluginKind::Validator | PluginKind::BuildProvider | PluginKind::FormatterProvider => false,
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
        if !paths.insert(path_collision_key(&file.relative_path)) {
            return Err(PluginError::InvalidInput(format!(
                "generated output paths collide on a case-insensitive filesystem: {:?}",
                file.relative_path
            )));
        }
    }
    Ok(())
}

/// Conservative key for the case-insensitive, separator-insensitive comparison
/// performed by NTFS and the default macOS filesystem. Unicode uppercase is an
/// over-approximation of the platform case table, so it can reject a pair that
/// would not actually collide, but it never accepts a real collision.
fn path_collision_key(path: &str) -> String {
    path.replace('\\', "/").to_uppercase()
}

const MAX_RELATIVE_PATH_BYTES: usize = 4096;

fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end_matches([' ', '.'])
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let bytes = stem.as_bytes();
    (stem.starts_with("COM") || stem.starts_with("LPT"))
        && bytes.len() == 4
        && bytes[3].is_ascii_digit()
        && bytes[3] != b'0'
}

fn validate_relative_path(path: &str, allow_current_directory: bool) -> Result<(), PluginError> {
    let valid_current_directory = allow_current_directory && path == ".";
    if path.is_empty()
        || path.len() > MAX_RELATIVE_PATH_BYTES
        || path.starts_with(['/', '\\'])
        || path.contains(':')
        || path.contains('\0')
        || path.chars().any(char::is_control)
        || (!valid_current_directory
            && path
                .split(['/', '\\'])
                .any(|part| part.is_empty() || part == "." || part == ".."))
    {
        return Err(PluginError::InvalidInput(format!(
            "path is not a safe relative path: {path:?}"
        )));
    }
    if !valid_current_directory {
        for segment in path.split(['/', '\\']) {
            if segment.ends_with(['.', ' ']) {
                return Err(PluginError::InvalidInput(format!(
                    "path has a segment that Windows would silently rewrite: {path:?}"
                )));
            }
            if is_windows_reserved_name(segment) {
                return Err(PluginError::InvalidInput(format!(
                    "path uses a reserved Windows device name: {path:?}"
                )));
            }
        }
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
        if !paths.insert(path_collision_key(&file.path)) {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationSeverity {
    Error,
    Warning,
    Info,
}

impl Serialize for ValidationSeverity {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        })
    }
}

/// One read-only staged file offered to a validator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedFile {
    pub path: String,
    pub contents: String,
}

impl StagedFile {
    pub fn validate_path(&self) -> Result<(), PluginError> {
        validate_relative_path(&self.path, false)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationDiagnostic {
    pub severity: ValidationSeverity,
    pub code: String,
    pub path: String,
    pub line: Option<u64>,
    pub column: Option<u64>,
    pub message: String,
    pub blocks_publication: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationStatus {
    Passed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationReport {
    pub status: ValidationStatus,
    pub diagnostics: Vec<ValidationDiagnostic>,
}

impl ValidationReport {
    pub const MAX_DIAGNOSTICS: usize = 256;
    pub const MAX_CODE_CHARS: usize = 128;
    pub const MAX_MESSAGE_CHARS: usize = 2048;

    /// Validate the report against the exact staged paths the host sent.
    ///
    /// Paths must match exactly (a case-insensitive alias is not accepted),
    /// codes and messages are bounded, and zero line/column values are invalid.
    pub fn validate(&self, staged_paths: &[String]) -> Result<(), PluginError> {
        if self.diagnostics.len() > Self::MAX_DIAGNOSTICS {
            return Err(PluginError::InvalidInput(format!(
                "validator returned more than {} diagnostics",
                Self::MAX_DIAGNOSTICS
            )));
        }
        for diagnostic in &self.diagnostics {
            let valid_code = !diagnostic.code.is_empty()
                && diagnostic.code.len() <= Self::MAX_CODE_CHARS
                && diagnostic
                    .code
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
            if !valid_code {
                return Err(PluginError::InvalidInput(format!(
                    "validator returned an invalid diagnostic code: {:?}",
                    diagnostic.code
                )));
            }
            if diagnostic.message.trim().is_empty()
                || diagnostic.message.chars().count() > Self::MAX_MESSAGE_CHARS
                || diagnostic.message.chars().any(char::is_control)
            {
                return Err(PluginError::InvalidInput(
                    "validator returned an empty, oversized or unsafe diagnostic message"
                        .to_string(),
                ));
            }
            if !staged_paths.iter().any(|path| path == &diagnostic.path) {
                return Err(PluginError::InvalidInput(format!(
                    "validator referenced a path outside the staged output: {:?}",
                    diagnostic.path
                )));
            }
            if diagnostic.line == Some(0) || diagnostic.column == Some(0) {
                return Err(PluginError::InvalidInput(
                    "validator returned a zero line or column".to_string(),
                ));
            }
        }
        Ok(())
    }

    /// Host publication policy: a failed status, an error finding or an
    /// explicit blocking finding always blocks.
    pub fn blocks_publication(&self) -> bool {
        self.status == ValidationStatus::Failed
            || self.diagnostics.iter().any(|diagnostic| {
                diagnostic.blocks_publication || diagnostic.severity == ValidationSeverity::Error
            })
    }
}

pub trait Validator: Plugin {
    fn validate(&self, staged: &[StagedFile]) -> Result<ValidationReport, PluginError>;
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
    fn rejects_windows_device_names_rewritten_segments_and_separator_collisions() {
        for path in [
            "CON",
            "con.py",
            "src/NUL.txt",
            "aux/readme",
            "COM1.log",
            "lpt9",
            "trailing./file.py",
            "trailing /file.py",
            "file.py.",
            "file.py ",
            "bad\u{7}name.py",
            "bin/file.py:stream",
        ] {
            let file = GeneratedFile {
                relative_path: path.to_string(),
                contents: String::new(),
            };
            assert!(file.validate_path().is_err(), "accepted {path:?}");
        }

        // COM0 is not a reserved device name.
        GeneratedFile {
            relative_path: "com0.txt".to_string(),
            contents: String::new(),
        }
        .validate_path()
        .unwrap();

        // Backslash and slash name the same path on Windows.
        assert!(validate_generated_files(&[
            GeneratedFile {
                relative_path: "a/b.txt".to_string(),
                contents: String::new(),
            },
            GeneratedFile {
                relative_path: "A\\B.TXT".to_string(),
                contents: String::new(),
            },
        ])
        .is_err());

        assert!(validate_project_snapshot(&ProjectSnapshot {
            files: vec![
                SourceFile {
                    path: "src/models.ts".to_string(),
                    contents: String::new(),
                },
                SourceFile {
                    path: "src\\MODELS.ts".to_string(),
                    contents: String::new(),
                },
            ],
        })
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
    fn validates_signature_format_and_round_trips_through_json() {
        let signature = PluginSignature {
            algorithm: PLUGIN_SIGNATURE_ALGORITHM.to_string(),
            key_id: "a".repeat(PLUGIN_KEY_ID_HEX_LENGTH),
            public_key: "b".repeat(PLUGIN_PUBLIC_KEY_HEX_LENGTH),
            signature: "c".repeat(PLUGIN_SIGNATURE_HEX_LENGTH),
        };
        signature.validate_format().unwrap();
        let json = serde_json::to_value(&signature).unwrap();
        assert_eq!(json["algorithm"], "ed25519");
        let parsed: PluginSignature = serde_json::from_value(json).unwrap();
        assert_eq!(parsed, signature);

        let mut invalid = signature.clone();
        invalid.algorithm = "rsa".to_string();
        assert!(matches!(
            invalid.validate_format(),
            Err(PluginError::Unsupported(_))
        ));

        for mutation in [
            |value: &mut PluginSignature| value.key_id = "A".repeat(PLUGIN_KEY_ID_HEX_LENGTH),
            |value: &mut PluginSignature| value.public_key.truncate(62),
            |value: &mut PluginSignature| value.signature = "z".repeat(PLUGIN_SIGNATURE_HEX_LENGTH),
        ] {
            let mut invalid = signature.clone();
            mutation(&mut invalid);
            assert!(invalid.validate_format().is_err());
        }

        // Unknown fields are rejected instead of ignored.
        assert!(serde_json::from_str::<PluginSignature>(
            r#"{"algorithm":"ed25519","key_id":"aa","public_key":"bb","signature":"cc","extra":1}"#
        )
        .is_err());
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
