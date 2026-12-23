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
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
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
        Ok(())
    }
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
        let source_fingerprint = fingerprint_files(&files)?;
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
            if staged_fingerprint != source_fingerprint {
                return Err(PluginRuntimeError::InvalidManifest(
                    "plugin bundle changed while it was being installed".to_string(),
                ));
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
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for (relative, path, size) in files {
        hasher.update(relative.as_bytes());
        hasher.update([0]);
        hasher.update(size.to_le_bytes());
        hasher.update(std::fs::read(path)?);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// SHA-256 identity of an installed plugin bundle for provenance records.
///
/// This is an integrity digest, not a signature: it detects substitution or
/// corruption of bundle files but does not authenticate the publisher.
pub fn bundle_fingerprint(plugin: &InstalledPlugin) -> Result<String, PluginRuntimeError> {
    let files = collect_bundle_files(&plugin.directory)?;
    fingerprint_files(&files)
}

impl InstalledPlugin {
    /// SHA-256 identity of this installed bundle (integrity, not authenticity).
    pub fn fingerprint(&self) -> Result<String, PluginRuntimeError> {
        bundle_fingerprint(self)
    }
}
