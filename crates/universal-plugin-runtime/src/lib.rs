//! Process-isolated dynamic plugin runtime.
//!
//! Plugins are separate executables speaking a bounded newline-delimited JSON
//! protocol over stdio. The host never links plugin code into its own process,
//! validates every manifest and generated path, clears the plugin environment,
//! runs the plugin in an empty sandbox directory, and enforces message-size and
//! request-time limits. This is process isolation, not an OS-level security
//! sandbox: installed plugin executables still run with the permissions of the
//! user who launched UNIVERSAL, which is why installation is explicit and
//! trust is recorded in the manifest.

use ed25519_dalek::{Signature as Ed25519Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
pub use universal_plugin_api::PluginSignature;

pub const PLUGIN_PROTOCOL_VERSION: u32 = 1;
pub const PLUGIN_MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const PLUGIN_API_VERSION: u32 = 1;
pub const MAX_PLUGIN_MESSAGE_BYTES: usize = 1024 * 1024;
pub const MAX_PLUGIN_BUNDLE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_PLUGIN_BUNDLE_FILES: usize = 4096;
pub const MAX_PLUGIN_MANIFEST_BYTES: u64 = 64 * 1024;
pub const DEFAULT_PLUGIN_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Domain separator prepended to the bundle signing digest before it is
/// signed or verified. A signature made for another purpose cannot be replayed
/// as a plugin signature.
pub const PLUGIN_SIGNATURE_DOMAIN: &[u8] = b"UNIVERSAL-PLUGIN-BUNDLE-SIGNATURE-V1\0";

/// Domain separator for the signing digest itself, which hashes the bundle
/// with the manifest `signature` field excluded.
const PLUGIN_SIGNING_DIGEST_DOMAIN: &[u8] = b"UNIVERSAL-PLUGIN-SIGNING-DIGEST-V1\0";

const PLUGIN_MANIFEST_FILE: &str = "plugin.json";

#[derive(Debug)]
pub enum PluginRuntimeError {
    Io(std::io::Error),
    InvalidManifest(String),
    Unsupported(String),
    Protocol(String),
    Timeout(Duration),
    Plugin { kind: String, message: String },
    AlreadyInstalled(String),
    NotFound(String),
    Untrusted(String),
}

impl std::fmt::Display for PluginRuntimeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "I/O error: {error}"),
            Self::InvalidManifest(message) => {
                write!(formatter, "invalid plugin manifest: {message}")
            }
            Self::Unsupported(message) => {
                write!(formatter, "unsupported plugin request: {message}")
            }
            Self::Protocol(message) => write!(formatter, "plugin protocol error: {message}"),
            Self::Timeout(duration) => write!(
                formatter,
                "plugin did not answer within {} ms and was terminated",
                duration.as_millis()
            ),
            Self::Plugin { kind, message } => {
                write!(formatter, "plugin error ({kind}): {message}")
            }
            Self::AlreadyInstalled(id) => {
                write!(formatter, "plugin `{id}` is already installed")
            }
            Self::NotFound(id) => write!(formatter, "plugin `{id}` is not installed"),
            Self::Untrusted(message) => write!(formatter, "untrusted plugin: {message}"),
        }
    }
}

impl std::error::Error for PluginRuntimeError {}

impl From<std::io::Error> for PluginRuntimeError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for PluginRuntimeError {
    fn from(error: serde_json::Error) -> Self {
        Self::Protocol(error.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginPermissions {
    #[serde(default = "default_filesystem")]
    pub filesystem: String,
    #[serde(default)]
    pub network: bool,
    #[serde(default)]
    pub process: bool,
}

fn default_filesystem() -> String {
    "none".to_string()
}

/// Manifest of an installed dynamic plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DynamicPluginManifest {
    pub schema_version: u32,
    pub id: String,
    pub version: String,
    pub api_version: u32,
    /// One of language_frontend, framework_frontend, target_backend,
    /// dependency_mapper, validator, build_provider, formatter_provider.
    pub kind: String,
    pub license: String,
    /// Relative path of the plugin executable inside its bundle.
    pub entrypoint: String,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub permissions: PluginPermissions,
    /// Optional detached Ed25519 signature over the bundle signing digest.
    /// Older manifests without it remain valid: signatures are enforced only
    /// when present or when the trust policy requires them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<PluginSignature>,
}

impl DynamicPluginManifest {
    pub fn validate(&self) -> Result<(), PluginRuntimeError> {
        let valid_id = !self.id.is_empty()
            && self.id.len() <= 128
            && self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        if !valid_id {
            return Err(PluginRuntimeError::InvalidManifest(
                "id must be at most 128 lowercase ASCII letters, digits, or hyphens".to_string(),
            ));
        }
        if self.schema_version != PLUGIN_MANIFEST_SCHEMA_VERSION {
            return Err(PluginRuntimeError::InvalidManifest(format!(
                "schema_version {} is not supported (expected {PLUGIN_MANIFEST_SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        if self.version.trim().is_empty()
            || self.version.len() > 128
            || self.version.chars().any(char::is_control)
        {
            return Err(PluginRuntimeError::InvalidManifest(
                "version must be 1-128 printable characters".to_string(),
            ));
        }
        if self.api_version != PLUGIN_API_VERSION {
            return Err(PluginRuntimeError::Unsupported(format!(
                "plugin API version {} does not match supported version {PLUGIN_API_VERSION}",
                self.api_version
            )));
        }
        if !matches!(
            self.kind.as_str(),
            "language_frontend"
                | "framework_frontend"
                | "target_backend"
                | "dependency_mapper"
                | "validator"
                | "build_provider"
                | "formatter_provider"
        ) {
            return Err(PluginRuntimeError::InvalidManifest(format!(
                "unknown plugin kind `{}`",
                self.kind
            )));
        }
        if self.license.trim().is_empty() {
            return Err(PluginRuntimeError::InvalidManifest(
                "license must not be empty".to_string(),
            ));
        }
        validate_relative_path(&self.entrypoint)?;
        if self
            .source
            .as_ref()
            .is_some_and(|value| value.trim().is_empty())
            || self
                .target
                .as_ref()
                .is_some_and(|value| value.trim().is_empty())
        {
            return Err(PluginRuntimeError::InvalidManifest(
                "source and target must not be empty when present".to_string(),
            ));
        }
        match self.kind.as_str() {
            "language_frontend" | "framework_frontend" if self.source.is_none() => {
                return Err(PluginRuntimeError::InvalidManifest(
                    "frontend plugins must declare a source".to_string(),
                ))
            }
            "target_backend" if self.target.is_none() => {
                return Err(PluginRuntimeError::InvalidManifest(
                    "backend plugins must declare a target".to_string(),
                ))
            }
            "dependency_mapper" if self.source.is_none() || self.target.is_none() => {
                return Err(PluginRuntimeError::InvalidManifest(
                    "dependency mappers must declare source and target".to_string(),
                ))
            }
            _ => {}
        }
        if self.permissions.filesystem != "none" {
            return Err(PluginRuntimeError::Unsupported(format!(
                "filesystem permission `{}` is not supported; plugins receive data over the protocol only",
                self.permissions.filesystem
            )));
        }
        if self.permissions.network || self.permissions.process {
            return Err(PluginRuntimeError::Unsupported(
                "network and process permissions are not supported".to_string(),
            ));
        }
        if let Some(signature) = &self.signature {
            validate_signature(signature)?;
        }
        Ok(())
    }
}

/// Structural validation of a manifest signature. Cryptographic verification
/// needs the bundle and happens at install and load time.
fn validate_signature(signature: &PluginSignature) -> Result<(), PluginRuntimeError> {
    signature
        .validate_format()
        .map_err(|error| PluginRuntimeError::InvalidManifest(error.to_string()))?;
    let public_key = decode_hex_exact::<32>(&signature.public_key, "public key")?;
    let key_id = hex::encode(Sha256::digest(public_key));
    if key_id != signature.key_id {
        return Err(PluginRuntimeError::InvalidManifest(
            "signature key_id does not match the SHA-256 of its public key".to_string(),
        ));
    }
    Ok(())
}

fn decode_hex_exact<const N: usize>(
    value: &str,
    what: &str,
) -> Result<[u8; N], PluginRuntimeError> {
    let bytes = hex::decode(value).map_err(|error| {
        PluginRuntimeError::InvalidManifest(format!("signature {what} is not valid hex: {error}"))
    })?;
    bytes.try_into().map_err(|_| {
        PluginRuntimeError::InvalidManifest(format!("signature {what} must be {N} bytes"))
    })
}

/// Hex SHA-256 identity of an Ed25519 public key. This is the `key_id` used in
/// manifests and trust policies.
pub fn signature_key_id(public_key_hex: &str) -> Result<String, PluginRuntimeError> {
    let public_key = decode_hex_exact::<32>(public_key_hex, "public key")?;
    Ok(hex::encode(Sha256::digest(public_key)))
}

/// Exact message bytes an Ed25519 plugin signature covers for a signing digest:
/// [`PLUGIN_SIGNATURE_DOMAIN`] followed by the 64 lowercase hex characters of
/// the digest.
pub fn plugin_signature_payload(signing_digest: &str) -> Result<Vec<u8>, PluginRuntimeError> {
    if !is_lowercase_hex(signing_digest, 64) {
        return Err(PluginRuntimeError::InvalidManifest(
            "signing digest must be 64 lowercase hex characters".to_string(),
        ));
    }
    let mut payload = PLUGIN_SIGNATURE_DOMAIN.to_vec();
    payload.extend_from_slice(signing_digest.as_bytes());
    Ok(payload)
}

/// Cryptographic check of one Ed25519 signature over a bundle signing digest.
///
/// Success proves that the holder of the matching private key produced the
/// signature over exactly this digest. It does not prove that the key is
/// trusted; that decision belongs to the caller or the trust policy.
pub fn verify_plugin_signature(
    signature: &PluginSignature,
    signing_digest: &str,
) -> Result<(), PluginRuntimeError> {
    validate_signature(signature)?;
    let public_key = decode_hex_exact::<32>(&signature.public_key, "public key")?;
    let verifying_key = VerifyingKey::from_bytes(&public_key).map_err(|error| {
        PluginRuntimeError::InvalidManifest(format!("signature public key is invalid: {error}"))
    })?;
    let signature_bytes = decode_hex_exact::<64>(&signature.signature, "signature")?;
    let ed25519_signature = Ed25519Signature::from_bytes(&signature_bytes);
    let payload = plugin_signature_payload(signing_digest)?;
    verifying_key
        .verify_strict(&payload, &ed25519_signature)
        .map_err(|_| {
            PluginRuntimeError::Untrusted(format!(
                "Ed25519 signature by key `{}` does not verify over the bundle signing digest",
                signature.key_id
            ))
        })
}

fn validate_relative_path(path: &str) -> Result<(), PluginRuntimeError> {
    if path.is_empty()
        || path.len() > 4096
        || path.starts_with(['/', '\\'])
        || path.contains(':')
        || path.contains('\0')
        || path.chars().any(char::is_control)
    {
        return Err(PluginRuntimeError::InvalidManifest(format!(
            "path is not a safe relative path: {path:?}"
        )));
    }
    if path
        .split(['/', '\\'])
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(PluginRuntimeError::InvalidManifest(format!(
            "path is not a safe relative path: {path:?}"
        )));
    }
    Ok(())
}

fn safe_join(root: &Path, relative: &str) -> Result<PathBuf, PluginRuntimeError> {
    validate_relative_path(relative)?;
    Ok(root.join(relative.replace('\\', "/")))
}

/// True when `path` is a regular directory; false when it does not exist.
/// Symlinks and junctions are refused, so bookkeeping state can never be
/// redirected outside the plugin store.
fn checked_directory(path: &Path) -> Result<bool, PluginRuntimeError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(PluginRuntimeError::InvalidManifest(format!(
                    "plugin store path is not a regular directory: {}",
                    path.display()
                )));
            }
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledPlugin {
    pub manifest: DynamicPluginManifest,
    pub directory: PathBuf,
}

impl InstalledPlugin {
    pub fn entrypoint(&self) -> PathBuf {
        self.directory
            .join(self.manifest.entrypoint.replace('\\', "/"))
    }
}

fn read_manifest(path: &Path) -> Result<DynamicPluginManifest, PluginRuntimeError> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(PluginRuntimeError::InvalidManifest(
            "plugin.json must be a regular file".to_string(),
        ));
    }
    if metadata.len() > MAX_PLUGIN_MANIFEST_BYTES {
        return Err(PluginRuntimeError::InvalidManifest(format!(
            "plugin.json exceeds the {MAX_PLUGIN_MANIFEST_BYTES}-byte limit"
        )));
    }
    let bytes = std::fs::read(path)?;
    let manifest: DynamicPluginManifest = serde_json::from_slice(&bytes).map_err(|error| {
        PluginRuntimeError::InvalidManifest(format!("plugin.json is invalid: {error}"))
    })?;
    manifest.validate()?;
    Ok(manifest)
}

fn collect_bundle_files(bundle: &Path) -> Result<Vec<(String, PathBuf, u64)>, PluginRuntimeError> {
    fn walk(
        root: &Path,
        directory: &Path,
        files: &mut Vec<(String, PathBuf, u64)>,
        total_bytes: &mut u64,
    ) -> Result<(), PluginRuntimeError> {
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path)?;
            if metadata.file_type().is_symlink() {
                return Err(PluginRuntimeError::InvalidManifest(format!(
                    "plugin bundles must not contain symlinks: {}",
                    path.display()
                )));
            }
            if metadata.is_dir() {
                walk(root, &path, files, total_bytes)?;
                continue;
            }
            if !metadata.is_file() {
                return Err(PluginRuntimeError::InvalidManifest(format!(
                    "plugin bundles may contain only regular files: {}",
                    path.display()
                )));
            }
            if files.len() >= MAX_PLUGIN_BUNDLE_FILES {
                return Err(PluginRuntimeError::InvalidManifest(format!(
                    "plugin bundle exceeds the {MAX_PLUGIN_BUNDLE_FILES}-file limit"
                )));
            }
            *total_bytes = total_bytes.saturating_add(metadata.len());
            if *total_bytes > MAX_PLUGIN_BUNDLE_BYTES {
                return Err(PluginRuntimeError::InvalidManifest(format!(
                    "plugin bundle exceeds the {MAX_PLUGIN_BUNDLE_BYTES}-byte limit"
                )));
            }
            let relative = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            files.push((relative, path, metadata.len()));
        }
        Ok(())
    }

    let mut files = Vec::new();
    let mut total_bytes = 0u64;
    walk(bundle, bundle, &mut files, &mut total_bytes)?;
    files.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(files)
}

fn unique_suffix() -> u128 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let monotonic = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    (nanos << 16) | u128::from(monotonic & 0xffff)
}

/// Hidden directory inside the plugin store that keeps previous bundles so an
/// `install --replace` can be rolled back. Hidden names are never discovered
/// as installed plugins.
const VERSIONS_DIRECTORY: &str = ".versions";
/// How many previous bundles are retained per plugin.
const RETAINED_PLUGIN_VERSIONS: usize = 3;
/// Hidden digest-pinning policy file inside the plugin store.
const TRUST_POLICY_FILE: &str = ".trust.json";

/// One retained previous bundle of an installed plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedPluginVersion {
    /// SHA-256 of the retained bundle, when it could be computed when the
    /// bundle was retained (`None` for a bundle that was already unreadable).
    pub fingerprint: Option<String>,
    pub directory: PathBuf,
    /// Sort key; larger is newer.
    sequence: u128,
}

/// One trusted publisher key in the plugin trust policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedPluginKey {
    public_key: String,
    label: Option<String>,
}

impl TrustedPluginKey {
    /// Lowercase hex Ed25519 public key (32 bytes).
    pub fn public_key(&self) -> &str {
        &self.public_key
    }

    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PluginTrustEntry {
    pinned: Vec<String>,
    keys: Option<Vec<String>>,
}

/// Trust policy for dynamic plugin bundles: optional digest pinning and
/// optional Ed25519 publisher authentication.
///
/// The two checks are independent. Digest pinning answers "is this the
/// reviewed byte sequence?"; a signature answers "was it signed by a key this
/// policy trusts?". A matching digest never makes a signature valid, and a
/// valid signature never exempts a bundle from a pinned digest.
///
/// An empty policy is permissive (the default) and is a recorded residual
/// risk. `require_signatures` makes missing signatures fail closed, and any
/// listed `trusted_keys` make a signature by an unlisted key fail closed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginTrustPolicy {
    entries: BTreeMap<String, PluginTrustEntry>,
    trusted_keys: BTreeMap<String, TrustedPluginKey>,
    require_signatures: bool,
}

fn policy_error(message: impl Into<String>) -> PluginRuntimeError {
    PluginRuntimeError::InvalidManifest(message.into())
}

fn is_lowercase_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl PluginTrustPolicy {
    /// Parse the JSON policy:
    ///
    /// ```json
    /// {
    ///   "schema_version": 1,
    ///   "require_signatures": true,
    ///   "trusted_keys": {
    ///     "<key id>": {"public_key": "<64 hex>", "label": "release key"}
    ///   },
    ///   "plugins": {
    ///     "<id>": {"pinned": ["<sha256>"], "keys": ["<key id>"]}
    ///   }
    /// }
    /// ```
    ///
    /// All fields except `schema_version` are optional, so a digest-only
    /// policy from an earlier version keeps working.
    pub fn from_json(text: &str) -> Result<Self, PluginRuntimeError> {
        let value: serde_json::Value = serde_json::from_str(text)
            .map_err(|error| policy_error(format!("trust policy is invalid JSON: {error}")))?;
        let Some(object) = value.as_object() else {
            return Err(policy_error("trust policy must be a JSON object"));
        };
        for key in object.keys() {
            if !matches!(
                key.as_str(),
                "schema_version" | "plugins" | "trusted_keys" | "require_signatures"
            ) {
                return Err(policy_error(format!(
                    "trust policy has an unknown field `{key}`"
                )));
            }
        }
        if object
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            != Some(1)
        {
            return Err(policy_error("trust policy schema_version must be 1"));
        }
        let require_signatures = match object.get("require_signatures") {
            None => false,
            Some(value) => value.as_bool().ok_or_else(|| {
                policy_error("trust policy `require_signatures` must be a boolean")
            })?,
        };
        let mut trusted_keys = BTreeMap::new();
        if let Some(keys) = object.get("trusted_keys") {
            let Some(keys) = keys.as_object() else {
                return Err(policy_error(
                    "trust policy `trusted_keys` must be an object",
                ));
            };
            for (key_id, entry) in keys {
                if !is_lowercase_hex(key_id, 64) {
                    return Err(policy_error(format!(
                        "trust policy trusted key id `{key_id}` must be 64 lowercase hex characters"
                    )));
                }
                let Some(entry) = entry.as_object() else {
                    return Err(policy_error(format!(
                        "trust policy trusted key `{key_id}` must be an object"
                    )));
                };
                for key in entry.keys() {
                    if !matches!(key.as_str(), "public_key" | "label") {
                        return Err(policy_error(format!(
                            "trust policy trusted key `{key_id}` has an unknown field `{key}`"
                        )));
                    }
                }
                let Some(public_key) = entry.get("public_key").and_then(serde_json::Value::as_str)
                else {
                    return Err(policy_error(format!(
                        "trust policy trusted key `{key_id}` needs a string `public_key`"
                    )));
                };
                if !is_lowercase_hex(public_key, 64) {
                    return Err(policy_error(format!(
                        "trust policy trusted key `{key_id}` has an invalid Ed25519 public key"
                    )));
                }
                let public_key_bytes = hex::decode(public_key).expect("validated hex");
                if hex::encode(Sha256::digest(public_key_bytes)) != *key_id {
                    return Err(policy_error(format!(
                        "trust policy trusted key `{key_id}` does not match the SHA-256 of its public key"
                    )));
                }
                let label = match entry.get("label") {
                    None => None,
                    Some(label) => {
                        let Some(label) = label.as_str() else {
                            return Err(policy_error(format!(
                                "trust policy trusted key `{key_id}` label must be a string"
                            )));
                        };
                        if label.trim().is_empty()
                            || label.chars().count() > 128
                            || label.chars().any(char::is_control)
                        {
                            return Err(policy_error(format!(
                                "trust policy trusted key `{key_id}` label must be 1-128 printable characters"
                            )));
                        }
                        Some(label.to_string())
                    }
                };
                trusted_keys.insert(
                    key_id.clone(),
                    TrustedPluginKey {
                        public_key: public_key.to_string(),
                        label,
                    },
                );
            }
        }
        if require_signatures && trusted_keys.is_empty() {
            return Err(policy_error(
                "trust policy sets require_signatures but lists no trusted_keys",
            ));
        }
        let mut entries = BTreeMap::new();
        if let Some(plugins) = object.get("plugins") {
            let Some(plugins) = plugins.as_object() else {
                return Err(PluginRuntimeError::InvalidManifest(
                    "trust policy `plugins` must be an object".to_string(),
                ));
            };
            for (id, entry) in plugins {
                if id.is_empty() {
                    return Err(PluginRuntimeError::InvalidManifest(
                        "trust policy contains an empty plugin id".to_string(),
                    ));
                }
                let Some(entry) = entry.as_object() else {
                    return Err(PluginRuntimeError::InvalidManifest(format!(
                        "trust policy entry `{id}` must be an object"
                    )));
                };
                for key in entry.keys() {
                    if !matches!(key.as_str(), "pinned" | "keys") {
                        return Err(policy_error(format!(
                            "trust policy entry `{id}` has an unknown field `{key}`"
                        )));
                    }
                }
                let Some(pinned) = entry.get("pinned").and_then(serde_json::Value::as_array) else {
                    return Err(policy_error(format!(
                        "trust policy entry `{id}` needs a `pinned` array"
                    )));
                };
                if pinned.is_empty() {
                    return Err(policy_error(format!(
                        "trust policy entry `{id}` has no pinned digests"
                    )));
                }
                let mut digests = Vec::new();
                for digest in pinned {
                    let Some(digest) = digest.as_str() else {
                        return Err(policy_error(format!(
                            "trust policy entry `{id}` has a non-string digest"
                        )));
                    };
                    if !is_lowercase_hex(digest, 64) {
                        return Err(policy_error(format!(
                            "trust policy entry `{id}` has an invalid SHA-256 digest `{digest}`"
                        )));
                    }
                    digests.push(digest.to_string());
                }
                let keys = match entry.get("keys") {
                    None => None,
                    Some(value) => {
                        let Some(keys) = value.as_array() else {
                            return Err(policy_error(format!(
                                "trust policy entry `{id}` `keys` must be an array"
                            )));
                        };
                        if keys.is_empty() {
                            return Err(policy_error(format!(
                                "trust policy entry `{id}` has an empty `keys` array"
                            )));
                        }
                        let mut allowed = Vec::new();
                        for key in keys {
                            let Some(key) = key.as_str() else {
                                return Err(policy_error(format!(
                                    "trust policy entry `{id}` has a non-string key id"
                                )));
                            };
                            if !is_lowercase_hex(key, 64) {
                                return Err(policy_error(format!(
                                    "trust policy entry `{id}` has an invalid key id `{key}`"
                                )));
                            }
                            if !trusted_keys.contains_key(key) {
                                return Err(policy_error(format!(
                                    "trust policy entry `{id}` references key `{key}` which is not in trusted_keys"
                                )));
                            }
                            allowed.push(key.to_string());
                        }
                        Some(allowed)
                    }
                };
                entries.insert(
                    id.clone(),
                    PluginTrustEntry {
                        pinned: digests,
                        keys,
                    },
                );
            }
        }
        Ok(Self {
            entries,
            trusted_keys,
            require_signatures,
        })
    }

    pub fn load(path: &Path) -> Result<Self, PluginRuntimeError> {
        let metadata = std::fs::symlink_metadata(path)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(PluginRuntimeError::InvalidManifest(
                "trust policy must be a regular file".to_string(),
            ));
        }
        if metadata.len() > MAX_PLUGIN_TRUST_POLICY_BYTES {
            return Err(PluginRuntimeError::InvalidManifest(format!(
                "trust policy exceeds the {MAX_PLUGIN_TRUST_POLICY_BYTES}-byte limit"
            )));
        }
        let text = std::fs::read_to_string(path)?;
        Self::from_json(&text)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.trusted_keys.is_empty() && !self.require_signatures
    }

    pub fn pinned(&self, id: &str) -> Option<&[String]> {
        self.entries.get(id).map(|entry| entry.pinned.as_slice())
    }

    pub fn trusted_key(&self, key_id: &str) -> Option<&TrustedPluginKey> {
        self.trusted_keys.get(key_id)
    }

    pub fn require_signatures(&self) -> bool {
        self.require_signatures
    }

    /// Enforce digest pinning for one bundle digest. An empty entry list
    /// accepts everything; a non-empty one accepts only listed ids with a
    /// pinned digest.
    pub fn verify(&self, id: &str, fingerprint: &str) -> Result<(), PluginRuntimeError> {
        self.verify_digest(id, fingerprint)
    }

    fn verify_digest(&self, id: &str, fingerprint: &str) -> Result<(), PluginRuntimeError> {
        if self.entries.is_empty() {
            return Ok(());
        }
        let Some(entry) = self.entries.get(id) else {
            return Err(PluginRuntimeError::Unsupported(format!(
                "plugin `{id}` is not listed in the trust policy; pin its bundle digest in {TRUST_POLICY_FILE} before installing"
            )));
        };
        if !entry.pinned.iter().any(|digest| digest == fingerprint) {
            return Err(PluginRuntimeError::Unsupported(format!(
                "plugin `{id}` bundle digest {fingerprint} does not match any pinned digest ({})",
                entry.pinned.join(", ")
            )));
        }
        Ok(())
    }

    /// Enforce digest pinning and signature policy for one bundle.
    ///
    /// A signature is always cryptographically verified when present, even
    /// under a permissive policy. It additionally has to be made by a trusted
    /// key when the policy lists keys, and it is mandatory when
    /// `require_signatures` is set or the plugin entry restricts `keys`.
    pub fn verify_bundle(
        &self,
        id: &str,
        fingerprint: &str,
        signing_digest: &str,
        signature: Option<&PluginSignature>,
    ) -> Result<(), PluginRuntimeError> {
        self.verify_digest(id, fingerprint)?;
        let entry = self.entries.get(id);
        let restricted_keys = entry.and_then(|entry| entry.keys.as_deref());
        let signature_required = self.require_signatures || restricted_keys.is_some();
        let Some(signature) = signature else {
            return if signature_required {
                Err(PluginRuntimeError::Untrusted(format!(
                    "plugin `{id}` has no signature but the trust policy requires one"
                )))
            } else {
                Ok(())
            };
        };
        verify_plugin_signature(signature, signing_digest)?;
        if let Some(restricted) = restricted_keys {
            if !restricted.iter().any(|key| key == &signature.key_id) {
                return Err(PluginRuntimeError::Untrusted(format!(
                    "plugin `{id}` is signed by key `{}` which is not allowed for this plugin",
                    signature.key_id
                )));
            }
            return Ok(());
        }
        if !self.trusted_keys.is_empty() {
            let Some(trusted) = self.trusted_keys.get(&signature.key_id) else {
                return Err(PluginRuntimeError::Untrusted(format!(
                    "plugin `{id}` is signed by key `{}` which is not listed in trusted_keys",
                    signature.key_id
                )));
            };
            if trusted.public_key != signature.public_key {
                return Err(PluginRuntimeError::Untrusted(format!(
                    "plugin `{id}` signature public key does not match trusted key `{}`",
                    signature.key_id
                )));
            }
        }
        Ok(())
    }
}

const MAX_PLUGIN_TRUST_POLICY_BYTES: u64 = 256 * 1024;

/// User-scoped store of installed dynamic plugins.
#[derive(Debug, Clone)]
pub struct PluginStore {
    root: PathBuf,
    trust: PluginTrustPolicy,
}

impl PluginStore {
    pub fn open(root: PathBuf) -> Result<Self, PluginRuntimeError> {
        std::fs::create_dir_all(&root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
        }
        let root = root.canonicalize()?;
        let policy_path = root.join(TRUST_POLICY_FILE);
        let trust = if policy_path.exists() {
            PluginTrustPolicy::load(&policy_path)?
        } else {
            PluginTrustPolicy::default()
        };
        Ok(Self { root, trust })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn trust_policy(&self) -> &PluginTrustPolicy {
        &self.trust
    }

    pub fn discover(&self) -> Result<Vec<InstalledPlugin>, PluginRuntimeError> {
        let mut plugins = Vec::new();
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            let path = entry.path();
            let file_type = entry.file_type()?;
            // Staging/backup directories and any other hidden bookkeeping are
            // never installed plugins, even when they contain a valid manifest.
            if entry.file_name().to_string_lossy().starts_with('.')
                || file_type.is_symlink()
                || !file_type.is_dir()
            {
                continue;
            }
            let manifest_path = path.join(PLUGIN_MANIFEST_FILE);
            if !manifest_path.is_file() {
                continue;
            }
            let manifest = read_manifest(&manifest_path)?;
            let entrypoint = safe_join(&path, &manifest.entrypoint)?;
            let metadata = std::fs::symlink_metadata(&entrypoint)?;
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                return Err(PluginRuntimeError::InvalidManifest(format!(
                    "plugin `{}` entrypoint is missing or unsafe",
                    manifest.id
                )));
            }
            if plugins
                .iter()
                .any(|existing: &InstalledPlugin| existing.manifest.id == manifest.id)
            {
                return Err(PluginRuntimeError::InvalidManifest(format!(
                    "plugin `{}` is installed more than once",
                    manifest.id
                )));
            }
            // Loading a plugin is a trust decision: enforce digest pinning and
            // the signature policy here, so every dispatch path that discovers
            // plugins is protected without a separate call.
            let files = collect_bundle_files(&path)?;
            let identity = BundleIdentity::compute(&files, &manifest)?;
            self.trust.verify_bundle(
                &manifest.id,
                &identity.fingerprint,
                &identity.signing_digest,
                manifest.signature.as_ref(),
            )?;
            plugins.push(InstalledPlugin {
                manifest,
                directory: path,
            });
        }
        plugins.sort_by(|left, right| left.manifest.id.cmp(&right.manifest.id));
        Ok(plugins)
    }

    pub fn install(
        &self,
        bundle: &Path,
        replace: bool,
    ) -> Result<InstalledPlugin, PluginRuntimeError> {
        let bundle = bundle.canonicalize()?;
        if !bundle.is_dir() {
            return Err(PluginRuntimeError::InvalidManifest(
                "plugin bundle must be a directory".to_string(),
            ));
        }
        let manifest = read_manifest(&bundle.join(PLUGIN_MANIFEST_FILE))?;
        let entrypoint = safe_join(&bundle, &manifest.entrypoint)?;
        let metadata = std::fs::symlink_metadata(&entrypoint).map_err(|error| {
            PluginRuntimeError::InvalidManifest(format!(
                "entrypoint `{}` is unavailable: {error}",
                manifest.entrypoint
            ))
        })?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err(PluginRuntimeError::InvalidManifest(format!(
                "entrypoint `{}` must be a regular file inside the bundle",
                manifest.entrypoint
            )));
        }
        let files = collect_bundle_files(&bundle)?;
        let source_identity = BundleIdentity::compute(&files, &manifest)?;
        self.trust.verify_bundle(
            &manifest.id,
            &source_identity.fingerprint,
            &source_identity.signing_digest,
            manifest.signature.as_ref(),
        )?;
        let destination = self.root.join(&manifest.id);
        if destination.exists() {
            let metadata = std::fs::symlink_metadata(&destination)?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(PluginRuntimeError::InvalidManifest(format!(
                    "installed plugin path is not a regular directory: {}",
                    destination.display()
                )));
            }
            if !replace {
                return Err(PluginRuntimeError::AlreadyInstalled(manifest.id));
            }
        }
        let nonce = unique_suffix();
        let staging = self.root.join(format!(".staging-{}-{nonce}", manifest.id));
        std::fs::create_dir(&staging)?;
        let install = (|| -> Result<(), PluginRuntimeError> {
            for (relative, source, _) in &files {
                let target = safe_join(&staging, relative)?;
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(source, &target)?;
            }
            let staged_fingerprint = fingerprint_files(&collect_bundle_files(&staging)?)?;
            if staged_fingerprint != source_identity.fingerprint {
                return Err(PluginRuntimeError::InvalidManifest(
                    "plugin bundle changed while it was being installed".to_string(),
                ));
            }
            if replace && destination.exists() {
                let backup = self.retain_version(&manifest.id, nonce)?;
                match std::fs::rename(&staging, &destination) {
                    Ok(()) => {
                        let _ = self.prune_versions(&manifest.id);
                    }
                    Err(error) => {
                        let _ = std::fs::rename(&backup, &destination);
                        return Err(error.into());
                    }
                }
            } else {
                std::fs::rename(&staging, &destination)?;
            }
            Ok(())
        })();
        if install.is_err() {
            let _ = std::fs::remove_dir_all(&staging);
        }
        install?;
        Ok(InstalledPlugin {
            manifest,
            directory: destination,
        })
    }

    fn versions_directory(&self, id: &str) -> PathBuf {
        self.root.join(VERSIONS_DIRECTORY).join(id)
    }

    /// Move the current bundle into the hidden version history and return its
    /// new path. The digest is best-effort: an already unreadable bundle is
    /// still retained (with no fingerprint) instead of being destroyed.
    fn retain_version(&self, id: &str, sequence: u128) -> Result<PathBuf, PluginRuntimeError> {
        let current = self.root.join(id);
        let fingerprint = collect_bundle_files(&current)
            .and_then(|files| fingerprint_files(&files))
            .ok();
        let versions_root = self.root.join(VERSIONS_DIRECTORY);
        if !checked_directory(&versions_root)? {
            std::fs::create_dir(&versions_root)?;
        }
        let history = self.versions_directory(id);
        if !checked_directory(&history)? {
            std::fs::create_dir(&history)?;
        }
        let name = format!(
            "{sequence:039}-{}",
            fingerprint.as_deref().unwrap_or("unverified")
        );
        let retained = history.join(name);
        if retained.exists() {
            return Err(PluginRuntimeError::InvalidManifest(format!(
                "retained plugin version already exists: {}",
                retained.display()
            )));
        }
        std::fs::rename(&current, &retained)?;
        Ok(retained)
    }

    fn retained_versions(
        &self,
        id: &str,
    ) -> Result<Vec<RetainedPluginVersion>, PluginRuntimeError> {
        let versions_root = self.root.join(VERSIONS_DIRECTORY);
        if !checked_directory(&versions_root)? {
            return Ok(Vec::new());
        }
        let history = self.versions_directory(id);
        if !checked_directory(&history)? {
            return Ok(Vec::new());
        }
        let mut versions = Vec::new();
        for entry in std::fs::read_dir(&history)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_symlink() || !file_type.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let Some((sequence, fingerprint)) = name.split_once('-') else {
                continue;
            };
            let Ok(sequence) = sequence.parse::<u128>() else {
                continue;
            };
            versions.push(RetainedPluginVersion {
                fingerprint: (fingerprint != "unverified").then(|| fingerprint.to_string()),
                directory: entry.path(),
                sequence,
            });
        }
        versions.sort_by_key(|version| version.sequence);
        Ok(versions)
    }

    fn prune_versions(&self, id: &str) -> Result<(), PluginRuntimeError> {
        let versions = self.retained_versions(id)?;
        if versions.len() <= RETAINED_PLUGIN_VERSIONS {
            return Ok(());
        }
        for version in &versions[..versions.len() - RETAINED_PLUGIN_VERSIONS] {
            std::fs::remove_dir_all(&version.directory)?;
        }
        Ok(())
    }

    /// Public view of the retained bundles for a plugin, oldest first.
    pub fn history(&self, id: &str) -> Result<Vec<RetainedPluginVersion>, PluginRuntimeError> {
        self.retained_versions(id)
    }

    /// Roll back to the newest retained bundle. The bundle being replaced is
    /// itself retained, so a second rollback returns to it (undo/redo).
    pub fn rollback(&self, id: &str) -> Result<InstalledPlugin, PluginRuntimeError> {
        if id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err(PluginRuntimeError::InvalidManifest(
                "invalid plugin id".to_string(),
            ));
        }
        let destination = self.root.join(id);
        match std::fs::symlink_metadata(&destination) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => {
                return Err(PluginRuntimeError::InvalidManifest(format!(
                    "installed plugin path is not a regular directory: {}",
                    destination.display()
                )))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(PluginRuntimeError::NotFound(id.to_string()))
            }
            Err(error) => return Err(error.into()),
        }
        let mut versions = self.retained_versions(id)?;
        let Some(previous) = versions.pop() else {
            return Err(PluginRuntimeError::NotFound(format!(
                "{id} has no retained version to roll back to"
            )));
        };
        // A retained bundle becomes installed code, so it has to satisfy the
        // current trust policy before the rename, not after it.
        let previous_manifest = read_manifest(&previous.directory.join(PLUGIN_MANIFEST_FILE))?;
        let previous_files = collect_bundle_files(&previous.directory)?;
        let previous_identity = BundleIdentity::compute(&previous_files, &previous_manifest)?;
        self.trust.verify_bundle(
            id,
            &previous_identity.fingerprint,
            &previous_identity.signing_digest,
            previous_manifest.signature.as_ref(),
        )?;
        let nonce = unique_suffix();
        let parked = self.root.join(format!(".rollback-{id}-{nonce}"));
        std::fs::rename(&destination, &parked)?;
        if let Err(error) = std::fs::rename(&previous.directory, &destination) {
            let _ = std::fs::rename(&parked, &destination);
            return Err(error.into());
        }
        // Keep the bundle we rolled back from, with a fresh sequence number.
        let parked_fingerprint = collect_bundle_files(&parked)
            .and_then(|files| fingerprint_files(&files))
            .ok();
        let history = self.versions_directory(id);
        let name = format!(
            "{nonce:039}-{}",
            parked_fingerprint.as_deref().unwrap_or("unverified")
        );
        match std::fs::rename(&parked, history.join(name)) {
            Ok(()) => {
                let _ = self.prune_versions(id);
            }
            Err(error) => {
                // The rollback itself succeeded; failing to retain the newer
                // bundle is reported rather than silently ignored.
                return Err(error.into());
            }
        }
        let manifest = read_manifest(&destination.join(PLUGIN_MANIFEST_FILE))?;
        let entrypoint = safe_join(&destination, &manifest.entrypoint)?;
        if !entrypoint.is_file() {
            return Err(PluginRuntimeError::InvalidManifest(format!(
                "rolled back plugin `{id}` has no entrypoint"
            )));
        }
        Ok(InstalledPlugin {
            manifest,
            directory: destination,
        })
    }

    /// Compute the installed bundle digest and enforce the trust policy.
    pub fn verify_installed(&self, id: &str) -> Result<String, PluginRuntimeError> {
        let plugin = self
            .discover()?
            .into_iter()
            .find(|plugin| plugin.manifest.id == id)
            .ok_or_else(|| PluginRuntimeError::NotFound(id.to_string()))?;
        let fingerprint = plugin.fingerprint()?;
        self.trust.verify(id, &fingerprint)?;
        Ok(fingerprint)
    }

    pub fn remove(&self, id: &str) -> Result<(), PluginRuntimeError> {
        if id.is_empty()
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err(PluginRuntimeError::InvalidManifest(
                "invalid plugin id".to_string(),
            ));
        }
        let destination = self.root.join(id);
        if !destination.exists() {
            return Err(PluginRuntimeError::NotFound(id.to_string()));
        }
        let canonical = destination.canonicalize()?;
        if !canonical.starts_with(&self.root) || canonical == self.root {
            return Err(PluginRuntimeError::InvalidManifest(
                "plugin directory resolves outside the plugin store".to_string(),
            ));
        }
        std::fs::remove_dir_all(canonical)?;
        let _ = std::fs::remove_dir_all(self.versions_directory(id));
        Ok(())
    }
}

/// Maximum bytes buffered for one protocol line. A plugin that streams more
/// than this before a newline is refused instead of being buffered unboundedly.
const MAX_PLUGIN_LINE_BYTES: usize = MAX_PLUGIN_MESSAGE_BYTES;

fn oversized_line(limit: usize) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("response exceeds the {limit}-byte message limit"),
    )
}

/// Read one newline-terminated line without ever buffering more than `limit`
/// bytes, even when the peer never sends a newline.
fn read_bounded_line<R: BufRead>(reader: &mut R, limit: usize) -> std::io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let available = match reader.fill_buf() {
            Ok(buffer) => buffer,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            return Ok(if line.is_empty() { None } else { Some(line) });
        }
        match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => {
                let consumed = index + 1;
                if line.len() + consumed > limit {
                    return Err(oversized_line(limit));
                }
                line.extend_from_slice(&available[..consumed]);
                reader.consume(consumed);
                return Ok(Some(line));
            }
            None => {
                let length = available.len();
                if line.len() + length > limit {
                    return Err(oversized_line(limit));
                }
                line.extend_from_slice(available);
                reader.consume(length);
            }
        }
    }
}

/// A running plugin subprocess speaking the bounded JSON protocol.
pub struct PluginProcess {
    child: Arc<Mutex<Child>>,
    writer: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    writes: Option<Receiver<Result<(), String>>>,
    writer_thread: Option<std::thread::JoinHandle<()>>,
    responses: Option<Receiver<Result<String, String>>>,
    reader: Option<std::thread::JoinHandle<()>>,
    sandbox: PathBuf,
    next_id: u64,
    timeout: Duration,
}

impl PluginProcess {
    pub fn spawn(executable: &Path, timeout: Duration) -> Result<Self, PluginRuntimeError> {
        let executable = executable.canonicalize()?;
        if !executable.is_file() {
            return Err(PluginRuntimeError::InvalidManifest(format!(
                "plugin executable is not a regular file: {}",
                executable.display()
            )));
        }
        let sandbox = std::env::temp_dir().join(format!(
            "universal-plugin-sandbox-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        std::fs::create_dir_all(&sandbox)?;

        let mut command = Command::new(&executable);
        command
            .current_dir(&sandbox)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_clear();
        // A minimal platform environment keeps the process runnable without
        // exposing the caller's configuration or credentials.
        for key in ["SYSTEMROOT", "WINDIR", "TEMP", "TMP", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }

        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&sandbox);
                return Err(error.into());
            }
        };
        let stdin = match child.stdin.take() {
            Some(stdin) => stdin,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_dir_all(&sandbox);
                return Err(PluginRuntimeError::Protocol(
                    "plugin stdin is unavailable".to_string(),
                ));
            }
        };
        let stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_dir_all(&sandbox);
                return Err(PluginRuntimeError::Protocol(
                    "plugin stdout is unavailable".to_string(),
                ));
            }
        };

        // Requests are written by a dedicated thread so a plugin that stops
        // reading stdin can never block the host past its request deadline.
        let (writer, write_requests) = sync_channel::<Vec<u8>>(1);
        let (write_results, writes) = std::sync::mpsc::channel::<Result<(), String>>();
        let writer_thread = match std::thread::Builder::new()
            .name("universal-plugin-writer".to_string())
            .spawn(move || {
                let mut stdin = stdin;
                while let Ok(bytes) = write_requests.recv() {
                    let result = stdin
                        .write_all(&bytes)
                        .and_then(|()| stdin.flush())
                        .map_err(|error| error.to_string());
                    if write_results.send(result).is_err() {
                        break;
                    }
                }
            }) {
            Ok(handle) => handle,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_dir_all(&sandbox);
                return Err(error.into());
            }
        };

        let (sender, responses) = sync_channel(16);
        let reader = match std::thread::Builder::new()
            .name("universal-plugin-reader".to_string())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    match read_bounded_line(&mut reader, MAX_PLUGIN_LINE_BYTES) {
                        Ok(None) => {
                            let _ = sender.send(Err("plugin closed its output".to_string()));
                            break;
                        }
                        Ok(Some(line)) => {
                            let line = match String::from_utf8(line) {
                                Ok(line) => line,
                                Err(_) => {
                                    let _ = sender
                                        .send(Err("plugin output is not valid UTF-8".to_string()));
                                    break;
                                }
                            };
                            if sender.send(Ok(line)).is_err() {
                                break;
                            }
                        }
                        Err(error) => {
                            let _ = sender.send(Err(error.to_string()));
                            break;
                        }
                    }
                }
            }) {
            Ok(handle) => handle,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                drop(writer);
                let _ = writer_thread.join();
                let _ = std::fs::remove_dir_all(&sandbox);
                return Err(error.into());
            }
        };

        Ok(Self {
            child: Arc::new(Mutex::new(child)),
            writer: Some(writer),
            writes: Some(writes),
            writer_thread: Some(writer_thread),
            responses: Some(responses),
            reader: Some(reader),
            sandbox,
            next_id: 1,
            timeout,
        })
    }

    fn kill(&self) {
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub fn request(
        &mut self,
        method: &str,
        params: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, PluginRuntimeError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = serde_json::json!({"id": id, "method": method});
        if let Some(params) = params {
            message["params"] = params.clone();
        }
        let mut line = serde_json::to_vec(&message)?;
        line.push(b'\n');
        if line.len() > MAX_PLUGIN_MESSAGE_BYTES {
            return Err(PluginRuntimeError::Unsupported(format!(
                "request exceeds the {MAX_PLUGIN_MESSAGE_BYTES}-byte message limit"
            )));
        }
        let deadline = Instant::now() + self.timeout;

        // Discard write results left over from an earlier timed-out request so
        // they cannot be mistaken for this request's result.
        if let Some(writes) = self.writes.as_ref() {
            while writes.try_recv().is_ok() {}
        }
        let writer = self.writer.as_ref().ok_or_else(|| {
            PluginRuntimeError::Protocol("plugin request channel is unavailable".to_string())
        })?;
        if writer.send(line).is_err() {
            return Err(PluginRuntimeError::Protocol(
                "plugin writer has stopped".to_string(),
            ));
        }
        let writes = self.writes.as_ref().ok_or_else(|| {
            PluginRuntimeError::Protocol("plugin write channel is unavailable".to_string())
        })?;
        match writes.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                self.kill();
                return Err(PluginRuntimeError::Protocol(format!(
                    "could not write request to plugin: {error}"
                )));
            }
            Err(RecvTimeoutError::Timeout) => {
                self.kill();
                return Err(PluginRuntimeError::Timeout(self.timeout));
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.kill();
                return Err(PluginRuntimeError::Protocol(
                    "plugin write channel closed".to_string(),
                ));
            }
        }

        let responses = self.responses.as_ref().ok_or_else(|| {
            PluginRuntimeError::Protocol("plugin response channel is unavailable".to_string())
        })?;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.kill();
                return Err(PluginRuntimeError::Timeout(self.timeout));
            }
            match responses.recv_timeout(remaining) {
                Ok(Ok(line)) => {
                    let value: serde_json::Value = match serde_json::from_str(&line) {
                        Ok(value) => value,
                        Err(error) => {
                            self.kill();
                            return Err(PluginRuntimeError::Protocol(format!(
                                "plugin sent malformed JSON: {error}"
                            )));
                        }
                    };
                    if value["id"].as_u64() != Some(id) {
                        continue;
                    }
                    if let Some(error) = value.get("error") {
                        return Err(PluginRuntimeError::Plugin {
                            kind: error["kind"].as_str().unwrap_or("failed").to_string(),
                            message: error["message"]
                                .as_str()
                                .unwrap_or("plugin reported an error")
                                .to_string(),
                        });
                    }
                    return value.get("result").cloned().ok_or_else(|| {
                        self.kill();
                        PluginRuntimeError::Protocol("response has no result".to_string())
                    });
                }
                Ok(Err(error)) => {
                    // The reader stopped: the stream is desynchronized or the
                    // plugin is gone, so the process cannot answer again.
                    self.kill();
                    return Err(PluginRuntimeError::Protocol(error));
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.kill();
                    return Err(PluginRuntimeError::Timeout(self.timeout));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(PluginRuntimeError::Protocol(
                        "plugin response channel closed".to_string(),
                    ))
                }
            }
        }
    }

    pub fn shutdown(self) -> Result<(), PluginRuntimeError> {
        self.kill();
        Ok(())
    }
}

impl Drop for PluginProcess {
    fn drop(&mut self) {
        // Terminate first so both worker threads observe closed pipes, then
        // close their channels and join them.
        self.kill();
        self.writer.take();
        self.writes.take();
        if let Some(writer) = self.writer_thread.take() {
            let _ = writer.join();
        }
        self.responses.take();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let _ = std::fs::remove_dir_all(&self.sandbox);
    }
}

fn fingerprint_files(files: &[(String, PathBuf, u64)]) -> Result<String, PluginRuntimeError> {
    let mut hasher = Sha256::new();
    for (relative, path, size) in files {
        hasher.update(relative.as_bytes());
        hasher.update([0]);
        hasher.update(size.to_le_bytes());
        hasher.update(std::fs::read(path)?);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Canonical bytes of a manifest with its `signature` field removed. The
/// signature cannot cover itself, so it is excluded from the signing digest.
fn canonical_manifest_for_signing(
    manifest: &DynamicPluginManifest,
) -> Result<Vec<u8>, PluginRuntimeError> {
    let mut unsigned = manifest.clone();
    unsigned.signature = None;
    serde_json::to_vec(&unsigned).map_err(|error| {
        PluginRuntimeError::InvalidManifest(format!(
            "plugin manifest could not be canonicalized for signing: {error}"
        ))
    })
}

/// Integrity digest and signing digest of one bundle, computed from a single
/// read of each file so both describe exactly the same bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleIdentity {
    /// SHA-256 over the raw bundle files (the digest-pinning identity).
    pub fingerprint: String,
    /// SHA-256 over the bundle with `plugin.json` replaced by its canonical
    /// unsigned manifest (the digest an Ed25519 signature covers).
    pub signing_digest: String,
}

impl BundleIdentity {
    fn compute(
        files: &[(String, PathBuf, u64)],
        manifest: &DynamicPluginManifest,
    ) -> Result<Self, PluginRuntimeError> {
        let canonical_manifest = canonical_manifest_for_signing(manifest)?;
        let mut fingerprint = Sha256::new();
        let mut signing = Sha256::new();
        signing.update(PLUGIN_SIGNING_DIGEST_DOMAIN);
        for (relative, path, size) in files {
            let contents = std::fs::read(path)?;
            fingerprint.update(relative.as_bytes());
            fingerprint.update([0]);
            fingerprint.update(size.to_le_bytes());
            fingerprint.update(&contents);
            signing.update(relative.as_bytes());
            signing.update([0]);
            if relative == PLUGIN_MANIFEST_FILE {
                signing.update((canonical_manifest.len() as u64).to_le_bytes());
                signing.update(&canonical_manifest);
            } else {
                signing.update(size.to_le_bytes());
                signing.update(&contents);
            }
        }
        Ok(Self {
            fingerprint: hex::encode(fingerprint.finalize()),
            signing_digest: hex::encode(signing.finalize()),
        })
    }
}

/// SHA-256 identity of an installed plugin bundle for provenance records.
///
/// This is an integrity digest, not a signature: it detects substitution or
/// corruption of bundle files but does not authenticate the publisher.
pub fn bundle_fingerprint(plugin: &InstalledPlugin) -> Result<String, PluginRuntimeError> {
    let files = collect_bundle_files(&plugin.directory)?;
    fingerprint_files(&files)
}

/// SHA-256 digest covered by a bundle signature.
///
/// It commits to every file in the bundle (path, length and contents) and to
/// the canonical manifest with the `signature` field itself excluded. A
/// matching digest never proves authenticity; it only proves which bytes a
/// signature was checked against.
pub fn bundle_signing_digest(bundle: &Path) -> Result<String, PluginRuntimeError> {
    bundle_identity(bundle).map(|identity| identity.signing_digest)
}

/// Integrity digest and signing digest of a bundle directory.
pub fn bundle_identity(bundle: &Path) -> Result<BundleIdentity, PluginRuntimeError> {
    let manifest = read_manifest(&bundle.join(PLUGIN_MANIFEST_FILE))?;
    let files = collect_bundle_files(bundle)?;
    BundleIdentity::compute(&files, &manifest)
}

impl InstalledPlugin {
    /// SHA-256 identity of this installed bundle (integrity, not authenticity).
    pub fn fingerprint(&self) -> Result<String, PluginRuntimeError> {
        bundle_fingerprint(self)
    }

    /// SHA-256 digest covered by this bundle's Ed25519 signature.
    pub fn signing_digest(&self) -> Result<String, PluginRuntimeError> {
        let files = collect_bundle_files(&self.directory)?;
        BundleIdentity::compute(&files, &self.manifest).map(|identity| identity.signing_digest)
    }
}
