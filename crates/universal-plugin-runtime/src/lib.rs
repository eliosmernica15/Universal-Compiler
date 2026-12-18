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

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const PLUGIN_PROTOCOL_VERSION: u32 = 1;
pub const PLUGIN_MANIFEST_SCHEMA_VERSION: u32 = 1;
pub const PLUGIN_API_VERSION: u32 = 1;
pub const MAX_PLUGIN_MESSAGE_BYTES: usize = 1024 * 1024;
pub const MAX_PLUGIN_BUNDLE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_PLUGIN_BUNDLE_FILES: usize = 4096;
pub const MAX_PLUGIN_MANIFEST_BYTES: u64 = 64 * 1024;
pub const DEFAULT_PLUGIN_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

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
}

impl DynamicPluginManifest {
    pub fn validate(&self) -> Result<(), PluginRuntimeError> {
        let valid_id = !self.id.is_empty()
            && self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        if !valid_id {
            return Err(PluginRuntimeError::InvalidManifest(
                "id must contain lowercase ASCII letters, digits, or hyphens".to_string(),
            ));
        }
        if self.schema_version != PLUGIN_MANIFEST_SCHEMA_VERSION {
            return Err(PluginRuntimeError::InvalidManifest(format!(
                "schema_version {} is not supported (expected {PLUGIN_MANIFEST_SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        if self.version.trim().is_empty() {
            return Err(PluginRuntimeError::InvalidManifest(
                "version must not be empty".to_string(),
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
        Ok(())
    }
}

fn validate_relative_path(path: &str) -> Result<(), PluginRuntimeError> {
    if path.is_empty() || path.starts_with(['/', '\\']) || path.contains(':') || path.contains('\0')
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
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default()
}

/// User-scoped store of installed dynamic plugins.
#[derive(Debug, Clone)]
pub struct PluginStore {
    root: PathBuf,
}

impl PluginStore {
    pub fn open(root: PathBuf) -> Result<Self, PluginRuntimeError> {
        std::fs::create_dir_all(&root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self {
            root: root.canonicalize()?,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn discover(&self) -> Result<Vec<InstalledPlugin>, PluginRuntimeError> {
        let mut plugins = Vec::new();
        for entry in std::fs::read_dir(&self.root)? {
            let entry = entry?;
            let path = entry.path();
            if !entry.file_type()?.is_dir() {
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
        let destination = self.root.join(&manifest.id);
        if destination.starts_with(&self.root) && destination.exists() && !replace {
            return Err(PluginRuntimeError::AlreadyInstalled(manifest.id));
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
            if replace && destination.exists() {
                let backup = self.root.join(format!(".backup-{}-{nonce}", manifest.id));
                std::fs::rename(&destination, &backup)?;
                match std::fs::rename(&staging, &destination) {
                    Ok(()) => {
                        let _ = std::fs::remove_dir_all(backup);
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
        Ok(())
    }
}

/// A running plugin subprocess speaking the bounded JSON protocol.
pub struct PluginProcess {
    child: Arc<Mutex<Child>>,
    stdin: ChildStdin,
    responses: Receiver<Result<String, String>>,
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
        let stdin = child.stdin.take().ok_or_else(|| {
            PluginRuntimeError::Protocol("plugin stdin is unavailable".to_string())
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            PluginRuntimeError::Protocol("plugin stdout is unavailable".to_string())
        })?;
        let child = Arc::new(Mutex::new(child));
        let (sender, responses) = sync_channel(16);
        let reader = std::thread::Builder::new()
            .name("universal-plugin-reader".to_string())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) => {
                            let _ = sender.send(Err("plugin closed its output".to_string()));
                            break;
                        }
                        Ok(_) => {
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
            })?;

        Ok(Self {
            child,
            stdin,
            responses,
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
        self.stdin.write_all(&line)?;
        self.stdin.flush()?;

        let deadline = Instant::now() + self.timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.kill();
                return Err(PluginRuntimeError::Timeout(self.timeout));
            }
            match self.responses.recv_timeout(remaining) {
                Ok(Ok(line)) => {
                    if line.len() > MAX_PLUGIN_MESSAGE_BYTES {
                        self.kill();
                        return Err(PluginRuntimeError::Protocol(format!(
                            "response exceeds the {MAX_PLUGIN_MESSAGE_BYTES}-byte message limit"
                        )));
                    }
                    let value: serde_json::Value = serde_json::from_str(&line)?;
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
                        PluginRuntimeError::Protocol("response has no result".to_string())
                    });
                }
                Ok(Err(error)) => return Err(PluginRuntimeError::Protocol(error)),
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
        self.kill();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let _ = std::fs::remove_dir_all(&self.sandbox);
    }
}

/// SHA-256 identity of an installed plugin bundle for provenance records.
pub fn bundle_fingerprint(plugin: &InstalledPlugin) -> Result<String, PluginRuntimeError> {
    use sha2::{Digest, Sha256};
    let files = collect_bundle_files(&plugin.directory)?;
    let mut hasher = Sha256::new();
    for (relative, path, size) in files {
        hasher.update(relative.as_bytes());
        hasher.update([0]);
        hasher.update(size.to_le_bytes());
        hasher.update(std::fs::read(path)?);
    }
    Ok(hex::encode(hasher.finalize()))
}
