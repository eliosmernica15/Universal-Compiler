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

/// Validate a safe relative backend output directory (`.` means the output
/// root itself). The directory names where one target's files belong; it is
/// data only and grants no filesystem access.
pub fn validate_backend_output_directory(output_directory: &str) -> Result<(), PluginError> {
    validate_relative_path(output_directory, true).map_err(|_| {
        PluginError::InvalidInput(format!(
            "backend output directory is not a safe relative path: {output_directory:?}"
        ))
    })
}

/// Validate a scoped identifier carried by the dynamic plugin protocol
/// (frontend scope fields and backend `output_id`): a short, single token
/// with no whitespace, path separators, drive prefixes or control characters.
fn validate_scoped_identifier(field: &str, value: &str) -> Result<(), PluginError> {
    if value.is_empty()
        || value.len() > MAX_SCOPED_IDENTIFIER_BYTES
        || value.contains(['/', '\\', ':', '\0'])
        || value
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(PluginError::InvalidInput(format!(
            "{field} must be a 1-{MAX_SCOPED_IDENTIFIER_BYTES}-byte token without whitespace, path separators or control characters: {value:?}"
        )));
    }
    Ok(())
}

/// Validate a backend `output_id` sent in `backend.generate` params: the
/// stable identifier of the single target output being generated.
pub fn validate_backend_output_id(output_id: &str) -> Result<(), PluginError> {
    validate_scoped_identifier("output_id", output_id)
}

/// Outcome of [`validate_frontend_consumed_files`]: the files the frontend
/// claimed to consume, and the sent files it did not claim. Unconsumed files
/// are reported rather than treated as success; call
/// [`FrontendConsumedFiles::ensure_complete`] when a dispatch must account
/// for every sent file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendConsumedFiles {
    pub consumed: Vec<String>,
    pub unconsumed: Vec<String>,
}

impl FrontendConsumedFiles {
    /// True when every sent file was claimed as consumed.
    pub fn is_complete(&self) -> bool {
        self.unconsumed.is_empty()
    }

    /// Reject the dispatch when any sent file was left unconsumed.
    pub fn ensure_complete(&self) -> Result<(), PluginError> {
        if self.unconsumed.is_empty() {
            return Ok(());
        }
        Err(PluginError::InvalidInput(format!(
            "frontend did not consume every sent file; unconsumed: {:?}",
            self.unconsumed
        )))
    }
}

/// Validate a frontend plugin's `consumed_files` claim against the exact
/// paths the host sent in one scoped `frontend.parse` dispatch.
///
/// Every consumed path must be a safe relative path, must match a sent path
/// exactly (a case-insensitive alias is rejected as a path that was not
/// sent), and must not be duplicated. Sent files the frontend did not claim
/// are returned in [`FrontendConsumedFiles::unconsumed`] instead of being
/// silently accepted.
pub fn validate_frontend_consumed_files(
    sent_paths: &[String],
    consumed: &[String],
) -> Result<FrontendConsumedFiles, PluginError> {
    if sent_paths.len() > MAX_FRONTEND_FILES {
        return Err(PluginError::InvalidInput(format!(
            "frontend dispatch sent more than {MAX_FRONTEND_FILES} files"
        )));
    }
    let mut sent_exact = std::collections::BTreeSet::new();
    let mut sent_keys = std::collections::BTreeSet::new();
    for path in sent_paths {
        validate_relative_path(path, false)?;
        if !sent_keys.insert(path_collision_key(path)) {
            return Err(PluginError::InvalidInput(format!(
                "sent paths collide on a case-insensitive filesystem: {path:?}"
            )));
        }
        sent_exact.insert(path.clone());
    }
    let mut claimed_exact = std::collections::BTreeSet::new();
    let mut claimed_keys = std::collections::BTreeSet::new();
    for path in consumed {
        validate_relative_path(path, false)?;
        if !claimed_keys.insert(path_collision_key(path)) {
            return Err(PluginError::InvalidInput(format!(
                "frontend claimed a consumed file twice: {path:?}"
            )));
        }
        if !sent_exact.contains(path) {
            return Err(PluginError::InvalidInput(format!(
                "frontend claimed a consumed file that was not sent: {path:?}"
            )));
        }
        claimed_exact.insert(path.clone());
    }
    let unconsumed = sent_paths
        .iter()
        .filter(|path| !claimed_exact.contains(*path))
        .cloned()
        .collect();
    Ok(FrontendConsumedFiles {
        consumed: consumed.to_vec(),
        unconsumed,
    })
}

/// Validate generated files returned for one backend `output_directory` and
/// return them re-rooted relative to that directory.
///
/// Every generated path must pass [`GeneratedFile::validate_path`], must lie
/// strictly under `output_directory` (compared segment by segment,
/// case-insensitively, so `Backend/x` is under `backend` on a
/// case-insensitive filesystem), and must not collide with another returned
/// path after re-rooting. File counts and sizes are bounded by
/// [`MAX_BACKEND_OUTPUT_FILES`], [`MAX_BACKEND_OUTPUT_FILE_BYTES`] and
/// [`MAX_BACKEND_OUTPUT_TOTAL_BYTES`]. `output_directory = "."` confines
/// files to the output root itself.
pub fn validate_backend_output_confined(
    output_directory: &str,
    files: &[GeneratedFile],
) -> Result<Vec<GeneratedFile>, PluginError> {
    validate_backend_output_directory(output_directory)?;
    if files.len() > MAX_BACKEND_OUTPUT_FILES {
        return Err(PluginError::InvalidInput(format!(
            "backend generated more than {MAX_BACKEND_OUTPUT_FILES} files"
        )));
    }
    let output_segments: Vec<String> = if output_directory == "." {
        Vec::new()
    } else {
        output_directory
            .split(['/', '\\'])
            .map(path_collision_key)
            .collect()
    };
    let mut total_bytes = 0usize;
    let mut confined = Vec::with_capacity(files.len());
    for file in files {
        file.validate_path()?;
        if file.contents.len() > MAX_BACKEND_OUTPUT_FILE_BYTES {
            return Err(PluginError::InvalidInput(format!(
                "generated file exceeds the {MAX_BACKEND_OUTPUT_FILE_BYTES}-byte limit: {:?}",
                file.relative_path
            )));
        }
        total_bytes = total_bytes.saturating_add(file.contents.len());
        if total_bytes > MAX_BACKEND_OUTPUT_TOTAL_BYTES {
            return Err(PluginError::InvalidInput(format!(
                "generated files exceed the {MAX_BACKEND_OUTPUT_TOTAL_BYTES}-byte total limit"
            )));
        }
        let segments: Vec<&str> = file.relative_path.split(['/', '\\']).collect();
        let under_output = segments.len() > output_segments.len()
            && segments
                .iter()
                .take(output_segments.len())
                .zip(output_segments.iter())
                .all(|(segment, output)| path_collision_key(segment) == *output);
        if !under_output {
            return Err(PluginError::InvalidInput(format!(
                "generated file is outside its output directory {output_directory:?}: {:?}",
                file.relative_path
            )));
        }
        confined.push(GeneratedFile {
            relative_path: segments[output_segments.len()..].join("/"),
            contents: file.contents.clone(),
        });
    }
    validate_generated_files(&confined)?;
    Ok(confined)
}

/// Conservative key for the case-insensitive, separator-insensitive comparison
/// performed by NTFS and the default macOS filesystem. Unicode uppercase is an
/// over-approximation of the platform case table, so it can reject a pair that
/// would not actually collide, but it never accepts a real collision.
fn path_collision_key(path: &str) -> String {
    path.replace('\\', "/").to_uppercase()
}

/// Maximum length of one scoped-frontend identifier (`component_id`,
/// `group_id`, `language_id`, `semantic_profile`) or backend `output_id`.
pub const MAX_SCOPED_IDENTIFIER_BYTES: usize = 128;
/// Maximum number of files in one scoped frontend dispatch.
pub const MAX_FRONTEND_FILES: usize = 4096;
/// Maximum number of files one confined backend dispatch may return.
pub const MAX_BACKEND_OUTPUT_FILES: usize = 1024;
/// Maximum size of one generated file accepted by
/// [`validate_backend_output_confined`].
pub const MAX_BACKEND_OUTPUT_FILE_BYTES: usize = 1024 * 1024;
/// Maximum combined size of all generated files accepted by
/// [`validate_backend_output_confined`].
pub const MAX_BACKEND_OUTPUT_TOTAL_BYTES: usize = 8 * 1024 * 1024;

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

/// Optional scope of one `frontend.parse` dispatch in the dynamic plugin
/// protocol, identifying the selected source component/language group the
/// sent files belong to.
///
/// Every field is optional and additive: a host that knows no scope sends
/// none (the pre-multi-source request shape), and a plugin that does not
/// understand scope ignores the fields. A field that is present must be a
/// valid scoped identifier (see [`FrontendScope::validate`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FrontendScope {
    pub component_id: Option<String>,
    pub group_id: Option<String>,
    pub language_id: Option<String>,
    pub semantic_profile: Option<String>,
}

impl FrontendScope {
    /// True when no scope field is present (the legacy unscoped dispatch).
    pub fn is_empty(&self) -> bool {
        self.component_id.is_none()
            && self.group_id.is_none()
            && self.language_id.is_none()
            && self.semantic_profile.is_none()
    }

    /// Validate every present field as a single scoped identifier token.
    pub fn validate(&self) -> Result<(), PluginError> {
        for (field, value) in [
            ("component_id", &self.component_id),
            ("group_id", &self.group_id),
            ("language_id", &self.language_id),
            ("semantic_profile", &self.semantic_profile),
        ] {
            if let Some(value) = value {
                validate_scoped_identifier(field, value)?;
            }
        }
        Ok(())
    }
}

impl Serialize for FrontendScope {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let present = [
            &self.component_id,
            &self.group_id,
            &self.language_id,
            &self.semantic_profile,
        ]
        .iter()
        .filter(|value| value.is_some())
        .count();
        let mut state = serializer.serialize_struct("FrontendScope", present)?;
        if let Some(value) = &self.component_id {
            state.serialize_field("component_id", value)?;
        }
        if let Some(value) = &self.group_id {
            state.serialize_field("group_id", value)?;
        }
        if let Some(value) = &self.language_id {
            state.serialize_field("language_id", value)?;
        }
        if let Some(value) = &self.semantic_profile {
            state.serialize_field("semantic_profile", value)?;
        }
        state.end()
    }
}

impl<'de> Deserialize<'de> for FrontendScope {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ScopeVisitor;

        const FIELDS: &[&str] = &[
            "component_id",
            "group_id",
            "language_id",
            "semantic_profile",
        ];

        impl<'de> Visitor<'de> for ScopeVisitor {
            type Value = FrontendScope;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a frontend scope object")
            }

            fn visit_map<A>(self, mut map: A) -> Result<FrontendScope, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut component_id: Option<Option<String>> = None;
                let mut group_id: Option<Option<String>> = None;
                let mut language_id: Option<Option<String>> = None;
                let mut semantic_profile: Option<Option<String>> = None;
                while let Some(field) = map.next_key::<String>()? {
                    match field.as_str() {
                        "component_id" => {
                            if component_id.is_some() {
                                return Err(A::Error::duplicate_field("component_id"));
                            }
                            component_id = Some(map.next_value()?);
                        }
                        "group_id" => {
                            if group_id.is_some() {
                                return Err(A::Error::duplicate_field("group_id"));
                            }
                            group_id = Some(map.next_value()?);
                        }
                        "language_id" => {
                            if language_id.is_some() {
                                return Err(A::Error::duplicate_field("language_id"));
                            }
                            language_id = Some(map.next_value()?);
                        }
                        "semantic_profile" => {
                            if semantic_profile.is_some() {
                                return Err(A::Error::duplicate_field("semantic_profile"));
                            }
                            semantic_profile = Some(map.next_value()?);
                        }
                        other => return Err(A::Error::unknown_field(other, FIELDS)),
                    }
                }
                Ok(FrontendScope {
                    component_id: component_id.flatten(),
                    group_id: group_id.flatten(),
                    language_id: language_id.flatten(),
                    semantic_profile: semantic_profile.flatten(),
                })
            }
        }

        deserializer.deserialize_struct("FrontendScope", FIELDS, ScopeVisitor)
    }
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
    fn frontend_scope_round_trips_and_rejects_invalid_identifiers() {
        let scope = FrontendScope {
            component_id: Some("payments".to_string()),
            group_id: Some("payments-python".to_string()),
            language_id: Some("python".to_string()),
            semantic_profile: Some("python-3.11".to_string()),
        };
        scope.validate().unwrap();
        let json = serde_json::to_value(&scope).unwrap();
        assert_eq!(json["component_id"], "payments");
        assert_eq!(json["semantic_profile"], "python-3.11");
        let parsed: FrontendScope = serde_json::from_value(json).unwrap();
        assert_eq!(parsed, scope);

        // Absent fields stay absent on the wire and in the value.
        let empty = FrontendScope::default();
        assert!(empty.is_empty());
        assert_eq!(serde_json::to_value(&empty).unwrap(), serde_json::json!({}));
        let parsed: FrontendScope = serde_json::from_str("{}").unwrap();
        assert!(parsed.is_empty());

        // Unknown fields are rejected instead of ignored.
        assert!(serde_json::from_str::<FrontendScope>(r#"{"component":"x"}"#).is_err());

        for invalid in [
            FrontendScope {
                component_id: Some(String::new()),
                ..FrontendScope::default()
            },
            FrontendScope {
                group_id: Some("a/b".to_string()),
                ..FrontendScope::default()
            },
            FrontendScope {
                language_id: Some("py\\thon".to_string()),
                ..FrontendScope::default()
            },
            FrontendScope {
                semantic_profile: Some("has space".to_string()),
                ..FrontendScope::default()
            },
            FrontendScope {
                component_id: Some("x".repeat(MAX_SCOPED_IDENTIFIER_BYTES + 1)),
                ..FrontendScope::default()
            },
        ] {
            assert!(invalid.validate().is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn consumed_files_claim_must_match_sent_paths_exactly() {
        let sent = vec![
            "src/a.py".to_string(),
            "src/b.py".to_string(),
            "src/c.py".to_string(),
        ];

        let complete = validate_frontend_consumed_files(
            &sent,
            &[
                "src/c.py".to_string(),
                "src/a.py".to_string(),
                "src/b.py".to_string(),
            ],
        )
        .unwrap();
        assert!(complete.is_complete());
        complete.ensure_complete().unwrap();

        // Sent-but-unconsumed files are reported, not silently OK.
        let partial = validate_frontend_consumed_files(&sent, &["src/a.py".to_string()]).unwrap();
        assert!(!partial.is_complete());
        assert_eq!(
            partial.unconsumed,
            vec!["src/b.py".to_string(), "src/c.py".to_string()]
        );
        assert!(partial.ensure_complete().is_err());

        for claimed in [
            // A file the host never sent.
            vec!["src/a.py".to_string(), "src/never-sent.py".to_string()],
            // A case-insensitive alias of a sent path is not the sent path.
            vec!["SRC/A.PY".to_string()],
            // Duplicate claims.
            vec!["src/a.py".to_string(), "src/a.py".to_string()],
            // A path escaping the project.
            vec!["../outside.py".to_string()],
        ] {
            assert!(
                validate_frontend_consumed_files(&sent, &claimed).is_err(),
                "accepted {claimed:?}"
            );
        }
    }

    #[test]
    fn backend_output_must_be_confined_to_its_output_directory() {
        let files = vec![
            GeneratedFile {
                relative_path: "out/rust/src/lib.rs".to_string(),
                contents: "fn main() {}\n".to_string(),
            },
            GeneratedFile {
                relative_path: "Out/Rust/Cargo.toml".to_string(),
                contents: "[package]\n".to_string(),
            },
        ];
        let confined = validate_backend_output_confined("out/rust", &files).unwrap();
        assert_eq!(confined[0].relative_path, "src/lib.rs");
        assert_eq!(confined[1].relative_path, "Cargo.toml");

        // The output root itself confines any safe relative path.
        let root = validate_backend_output_confined(".", &files[..1]).unwrap();
        assert_eq!(root[0].relative_path, "out/rust/src/lib.rs");

        for (directory, generated) in [
            // Safe path, but under a different output directory.
            (
                "out/rust",
                vec![GeneratedFile {
                    relative_path: "out/python/main.py".to_string(),
                    contents: String::new(),
                }],
            ),
            // The output directory itself is not a file under it.
            (
                "out/rust",
                vec![GeneratedFile {
                    relative_path: "out/rust".to_string(),
                    contents: String::new(),
                }],
            ),
            // Case-colliding paths inside the output directory.
            (
                "out/rust",
                vec![
                    GeneratedFile {
                        relative_path: "out/rust/Models.rs".to_string(),
                        contents: String::new(),
                    },
                    GeneratedFile {
                        relative_path: "out/rust/models.rs".to_string(),
                        contents: String::new(),
                    },
                ],
            ),
            // Traversal out of the output directory.
            (
                "out/rust",
                vec![GeneratedFile {
                    relative_path: "../escape.rs".to_string(),
                    contents: String::new(),
                }],
            ),
        ] {
            assert!(
                validate_backend_output_confined(directory, &generated).is_err(),
                "accepted {directory:?} {generated:?}"
            );
        }

        // An unsafe output directory is refused before any file is checked.
        assert!(validate_backend_output_confined("../outside", &files).is_err());
        assert!(validate_backend_output_confined("", &files).is_err());
        assert!(validate_backend_output_directory("out/rust").is_ok());
        assert!(validate_backend_output_directory(".").is_ok());

        // Oversized single file contents are bounded.
        let oversized = vec![GeneratedFile {
            relative_path: "out/rust/big.rs".to_string(),
            contents: "x".repeat(MAX_BACKEND_OUTPUT_FILE_BYTES + 1),
        }];
        assert!(validate_backend_output_confined("out/rust", &oversized).is_err());
        assert!(validate_backend_output_id("rust").is_ok());
        assert!(validate_backend_output_id("").is_err());
        assert!(validate_backend_output_id("../rust").is_err());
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
