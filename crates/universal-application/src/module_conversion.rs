//! Project-module conversion from TypeScript semantic IR to Python and Rust.
//!
//! Unlike the bounded DTO slices, this path lowers interfaces, type aliases,
//! enums, and functions through the shared semantic IR. Each backend refuses
//! declarations it cannot represent faithfully instead of emitting
//! approximations, and output is staged and published atomically.

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use universal_config::{ConversionSpec, SourceSelectionKind};
use universal_core::{
    ArchitectureSpec, BinaryOperator, ClassMemberKind, Declaration, DeclarationKind,
    DependencyMapping, Envelope, Expression, ExpressionKind, LiteralValue, PrimitiveType,
    ProjectDependencyEdge, SemanticIr, Statement, StatementKind, TargetSpec, TypeDefinition,
    TypeRef, TypeRefKind, SCHEMA_VERSION,
};
use universal_plugin_api::{validate_generated_files, GeneratedFile, PluginError};
use universal_project::{
    extract_typescript_semantic_ir, ProjectSourceInventory, SelectionRequest, SelectionResolution,
};

use crate::{
    resolve_project_dependencies, run_staged_validation, target_ecosystems, unique_operation_nonce,
    write_file, ApplicationError, ExternalDependencyResolver, ExternalValidator, StagingDirectory,
    UniversalApplication,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleTarget {
    PythonDataclasses,
    RustModule,
    GoModule,
    /// A process-isolated plugin backend, identified by its installed plugin ID.
    External(String),
}

/// External backend invoked by the conversion pipeline.
///
/// Implementations live outside the compiler core (the CLI implements this
/// with the process-isolated plugin runtime), so no plugin code is linked into
/// or loaded by the host process.
pub trait ExternalBackend {
    fn id(&self) -> &str;
    fn generate(&self, ir: &SemanticIr) -> Result<Vec<GeneratedFile>, String>;
    /// Installed plugin version, when the adapter knows it.
    fn version(&self) -> Option<&str> {
        None
    }
    /// SHA-256 identity of the installed plugin bundle (integrity, not a signature).
    fn bundle_digest(&self) -> Option<&str> {
        None
    }
}

/// External language frontend invoked by the conversion pipeline.
///
/// The returned IR is validated by the host before it can reach a backend.
pub trait ExternalFrontend {
    fn id(&self) -> &str;
    fn parse(&self, sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, String>;
    /// Installed plugin version, when the adapter knows it.
    fn version(&self) -> Option<&str> {
        None
    }
    /// SHA-256 identity of the installed plugin bundle (integrity, not a signature).
    fn bundle_digest(&self) -> Option<&str> {
        None
    }
}

/// Bundle digests for plugins whose traits live outside this module and only
/// expose identity and version (`dependency_resolver`, `validator`).
#[derive(Debug, Clone, Copy, Default)]
pub struct PluginBundleIdentity<'a> {
    pub dependency_resolver: Option<&'a str>,
    pub validator: Option<&'a str>,
}

/// Optional process-isolated plugins for one module conversion.
#[derive(Clone, Copy, Default)]
pub struct ModulePluginSet<'a> {
    pub frontend: Option<&'a dyn ExternalFrontend>,
    pub backend: Option<&'a dyn ExternalBackend>,
    pub dependency_resolver: Option<&'a dyn ExternalDependencyResolver>,
    pub validator: Option<&'a dyn ExternalValidator>,
    pub bundle_identity: PluginBundleIdentity<'a>,
}

struct ConversionHooks<'a, C, P> {
    is_cancelled: &'a C,
    before_publish: &'a P,
    external_frontend: Option<&'a dyn ExternalFrontend>,
    external_resolver: Option<&'a dyn ExternalDependencyResolver>,
    external_validator: Option<&'a dyn ExternalValidator>,
    resolver_bundle_digest: Option<&'a str>,
    validator_bundle_digest: Option<&'a str>,
    /// Version-2 output list generalized beyond the legacy backend/shared roles.
    targets_override: Option<Vec<(String, ModuleTarget)>>,
}

const MAX_MODULE_IR_CACHE_ENTRIES: usize = 32;
const MAX_MODULE_IR_CACHE_BYTES: usize = 32 * 1024 * 1024;
const MAX_MODULE_OUTPUT_CACHE_ENTRIES: usize = 16;
const MAX_MODULE_OUTPUT_CACHE_BYTES: usize = 16 * 1024 * 1024;
/// In-memory output-cache key layout. Bump when the material mixed into a key changes.
/// Version 3 invalidates entries generated while optional-value rendering was
/// context-insensitive.
const MODULE_OUTPUT_CACHE_SCHEMA_VERSION: u32 = 3;
/// On-disk output-cache entry layout. Bump when the stored entry shape changes.
const MODULE_OUTPUT_DISK_SCHEMA_VERSION: u32 = 3;
const MAX_MODULE_OUTPUT_DISK_ENTRIES: usize = 64;
const MAX_MODULE_OUTPUT_DISK_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MODULE_OUTPUT_DISK_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
const MAX_MODULE_OUTPUT_DISK_SCAN_ENTRIES: usize = 10_000;
/// Conservative estimate of cached IR bytes per source byte (see `extract_module_ir_cached`).
const IR_BYTES_PER_SOURCE_BYTE: usize = 64;

struct ModuleIrCacheEntry {
    key: String,
    ir: SemanticIr,
    /// SHA-256 of the IR's canonical serialization, re-verified before reuse.
    digest: String,
    serialized_size: usize,
}

static MODULE_IR_CACHE: OnceLock<Mutex<VecDeque<ModuleIrCacheEntry>>> = OnceLock::new();
static MODULE_IR_COUNTERS: crate::CacheCounters = crate::CacheCounters::new();

/// One reused target output: the generated files plus the integrity digests
/// that must still match before any file is reused.
struct ModuleOutputCacheEntry {
    key: String,
    ir_digest: String,
    files: Vec<GeneratedFile>,
    file_digests: Vec<String>,
    payload_digest: String,
    serialized_size: usize,
}

static MODULE_OUTPUT_CACHE: OnceLock<Mutex<VecDeque<ModuleOutputCacheEntry>>> = OnceLock::new();
static MODULE_OUTPUT_COUNTERS: crate::CacheCounters = crate::CacheCounters::new();
/// Counters for the persistent level only; the in-memory row reports the rest.
static MODULE_OUTPUT_DISK_COUNTERS: crate::CacheCounters = crate::CacheCounters::new();

fn module_ir_cache() -> &'static Mutex<VecDeque<ModuleIrCacheEntry>> {
    MODULE_IR_CACHE.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn module_output_cache() -> &'static Mutex<VecDeque<ModuleOutputCacheEntry>> {
    MODULE_OUTPUT_CACHE.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// Every module-path cache with its counters, for `universal cache stats`.
pub(crate) fn module_cache_snapshots() -> Vec<crate::CacheSnapshot> {
    let mut snapshots = Vec::new();
    {
        let entries = module_ir_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshots.push(crate::CacheSnapshot {
            name: "module-ir".to_string(),
            persistent: false,
            entries: entries.len(),
            bytes: entries.iter().map(|entry| entry.serialized_size).sum(),
            max_entries: MAX_MODULE_IR_CACHE_ENTRIES,
            max_bytes: MAX_MODULE_IR_CACHE_BYTES,
            hits: crate::CacheCounters::value(&MODULE_IR_COUNTERS.hits),
            misses: crate::CacheCounters::value(&MODULE_IR_COUNTERS.misses),
            bypassed: crate::CacheCounters::value(&MODULE_IR_COUNTERS.bypassed),
            evicted: crate::CacheCounters::value(&MODULE_IR_COUNTERS.evicted),
            corrupted: crate::CacheCounters::value(&MODULE_IR_COUNTERS.corrupted),
            schema_version: crate::CACHE_KEY_SCHEMA_VERSION,
        });
    }
    {
        let entries = module_output_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshots.push(crate::CacheSnapshot {
            name: "module-output".to_string(),
            persistent: false,
            entries: entries.len(),
            bytes: entries.iter().map(|entry| entry.serialized_size).sum(),
            max_entries: MAX_MODULE_OUTPUT_CACHE_ENTRIES,
            max_bytes: MAX_MODULE_OUTPUT_CACHE_BYTES,
            hits: crate::CacheCounters::value(&MODULE_OUTPUT_COUNTERS.hits),
            misses: crate::CacheCounters::value(&MODULE_OUTPUT_COUNTERS.misses),
            bypassed: crate::CacheCounters::value(&MODULE_OUTPUT_COUNTERS.bypassed),
            evicted: crate::CacheCounters::value(&MODULE_OUTPUT_COUNTERS.evicted),
            corrupted: crate::CacheCounters::value(&MODULE_OUTPUT_COUNTERS.corrupted),
            schema_version: MODULE_OUTPUT_CACHE_SCHEMA_VERSION,
        });
    }
    {
        let disk = module_output_disk_snapshot();
        snapshots.push(crate::CacheSnapshot {
            name: "module-output-disk".to_string(),
            persistent: true,
            entries: disk.entries,
            bytes: disk.bytes.min(usize::MAX as u64) as usize,
            max_entries: disk.max_entries,
            max_bytes: disk.max_bytes.min(usize::MAX as u64) as usize,
            hits: crate::CacheCounters::value(&MODULE_OUTPUT_DISK_COUNTERS.hits),
            misses: crate::CacheCounters::value(&MODULE_OUTPUT_DISK_COUNTERS.misses),
            bypassed: crate::CacheCounters::value(&MODULE_OUTPUT_DISK_COUNTERS.bypassed),
            evicted: crate::CacheCounters::value(&MODULE_OUTPUT_DISK_COUNTERS.evicted),
            corrupted: crate::CacheCounters::value(&MODULE_OUTPUT_DISK_COUNTERS.corrupted),
            schema_version: disk.schema_version,
        });
    }
    {
        let entries = module_file_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshots.push(crate::CacheSnapshot {
            name: "module-files".to_string(),
            persistent: false,
            entries: entries.len(),
            bytes: entries.iter().map(|entry| entry.serialized_size).sum(),
            max_entries: MAX_MODULE_FILE_CACHE_ENTRIES,
            max_bytes: MAX_MODULE_FILE_CACHE_BYTES,
            hits: crate::CacheCounters::value(&MODULE_FILE_COUNTERS.hits),
            misses: crate::CacheCounters::value(&MODULE_FILE_COUNTERS.misses),
            bypassed: crate::CacheCounters::value(&MODULE_FILE_COUNTERS.bypassed),
            evicted: crate::CacheCounters::value(&MODULE_FILE_COUNTERS.evicted),
            corrupted: crate::CacheCounters::value(&MODULE_FILE_COUNTERS.corrupted),
            schema_version: MODULE_FILE_CACHE_SCHEMA_VERSION,
        });
    }
    {
        let disk = module_file_disk_snapshot();
        snapshots.push(crate::CacheSnapshot {
            name: "module-files-disk".to_string(),
            persistent: true,
            entries: disk.entries,
            bytes: disk.bytes.min(usize::MAX as u64) as usize,
            max_entries: disk.max_entries,
            max_bytes: disk.max_bytes.min(usize::MAX as u64) as usize,
            hits: crate::CacheCounters::value(&MODULE_FILE_DISK_COUNTERS.hits),
            misses: crate::CacheCounters::value(&MODULE_FILE_DISK_COUNTERS.misses),
            bypassed: crate::CacheCounters::value(&MODULE_FILE_DISK_COUNTERS.bypassed),
            evicted: crate::CacheCounters::value(&MODULE_FILE_DISK_COUNTERS.evicted),
            corrupted: crate::CacheCounters::value(&MODULE_FILE_DISK_COUNTERS.corrupted),
            schema_version: disk.schema_version,
        });
    }
    snapshots
}

/// Drops both in-memory module caches; returns the number of entries removed.
pub(crate) fn clear_module_caches() -> usize {
    let mut removed = 0;
    {
        let mut entries = module_ir_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        removed += entries.len();
        entries.clear();
    }
    {
        let mut entries = module_output_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        removed += entries.len();
        entries.clear();
    }
    {
        let mut entries = module_file_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        removed += entries.len();
        entries.clear();
    }
    removed
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Writer adapter so a value can be hashed without materializing its serialized form.
struct Sha256Writer(Sha256);

impl std::io::Write for Sha256Writer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// SHA-256 of the canonical JSON serialization of the whole IR.
///
/// The whole project is one digest on purpose: it covers every module's content
/// and therefore every transitive dependency a generated file could observe.
/// Serialization streams straight into the hasher instead of building a
/// `serde_json::Value` tree, which is what made whole-IR serialization expensive.
fn ir_digest(ir: &SemanticIr) -> Result<String, ApplicationError> {
    let mut writer = Sha256Writer(Sha256::new());
    serde_json::to_writer(&mut writer, ir)
        .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
    Ok(hex::encode(writer.0.finalize()))
}

/// Built-in frontend restricted to an explicit subset of a language group's
/// files (wizard/component file selection). The host validates its IR exactly
/// like an external frontend's IR, and spans outside the selected files are
/// impossible because unselected sources are never handed to the extractor.
struct RestrictedFilesFrontend {
    language: String,
    frontend_id: String,
    selected_paths: BTreeSet<String>,
}

impl RestrictedFilesFrontend {
    fn new(language: &str, selected_paths: BTreeSet<String>) -> Self {
        Self {
            language: language.to_string(),
            frontend_id: format!("builtin-{language}"),
            selected_paths,
        }
    }
}

impl ExternalFrontend for RestrictedFilesFrontend {
    fn id(&self) -> &str {
        &self.frontend_id
    }

    fn version(&self) -> Option<&str> {
        Some(env!("CARGO_PKG_VERSION"))
    }

    fn parse(&self, sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, String> {
        let selected = sources
            .iter()
            .filter(|(path, _)| self.selected_paths.contains(path))
            .cloned()
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err(format!(
                "the {} selection contains no readable source files",
                self.language
            ));
        }
        let extracted = match self.language.as_str() {
            "typescript" | "javascript" => extract_typescript_semantic_ir(&selected),
            "python" => universal_project::extract_python_semantic_ir(&selected),
            "go" => universal_project::extract_go_semantic_ir(&selected),
            "java" => universal_project::extract_java_semantic_ir(&selected),
            "rust" => universal_project::extract_rust_semantic_ir(&selected),
            "c" => universal_project::extract_c_semantic_ir(&selected),
            "cpp" => universal_project::extract_cpp_semantic_ir(&selected),
            "csharp" => universal_project::extract_csharp_semantic_ir(&selected),
            "kotlin" => universal_project::extract_kotlin_semantic_ir(&selected),
            "dart" => universal_project::extract_dart_semantic_ir(&selected),
            "swift" => universal_project::extract_swift_semantic_ir(&selected),
            "scala" => universal_project::extract_scala_semantic_ir(&selected),
            "zig" => universal_project::extract_zig_semantic_ir(&selected),
            "php" => universal_project::extract_php_semantic_ir(&selected),
            "vbnet" => universal_project::extract_vbnet_semantic_ir(&selected),
            "objective-c" => universal_project::extract_objc_semantic_ir(&selected),
            other => {
                return Err(format!(
                    "no built-in semantic frontend for restricted selection `{other}`"
                ))
            }
        };
        extracted.map_err(|error| error.to_string())
    }
}

fn extract_module_ir_cached(
    source_fingerprint: &str,
    language: &str,
    sources: &[(String, Vec<u8>)],
) -> Result<(SemanticIr, &'static str), universal_project::ProjectError> {
    let key = crate::deterministic_plan_id(
        source_fingerprint,
        &format!("module-ir-v2-{language}"),
        universal_core::SEMANTIC_IR_VERSION,
    );
    let cache = module_ir_cache();
    {
        let mut entries = cache.lock().map_err(|_| {
            universal_project::ProjectError::Scan("module IR cache lock was poisoned".to_string())
        })?;
        if let Some(position) = entries.iter().position(|entry| entry.key == key) {
            let entry = entries.remove(position).ok_or_else(|| {
                universal_project::ProjectError::Scan(
                    "module IR cache entry disappeared".to_string(),
                )
            })?;
            // Verify the payload digest before reuse: a tampered or corrupted
            // entry is discarded and re-extracted, never returned.
            let digest = ir_digest(&entry.ir).map_err(|error| {
                universal_project::ProjectError::Scan(format!(
                    "cached module IR could not be digested: {error}"
                ))
            })?;
            if digest == entry.digest {
                let ir = entry.ir.clone();
                entries.push_back(entry);
                crate::CacheCounters::record(&MODULE_IR_COUNTERS.hits);
                return Ok((ir, "hit"));
            }
            crate::CacheCounters::record(&MODULE_IR_COUNTERS.corrupted);
        }
    }

    let ir = match language {
        "python" => universal_project::extract_python_semantic_ir(sources)?,
        "go" => universal_project::extract_go_semantic_ir(sources)?,
        "java" => universal_project::extract_java_semantic_ir(sources)?,
        "rust" => universal_project::extract_rust_semantic_ir(sources)?,
        "c" => universal_project::extract_c_semantic_ir(sources)?,
        "cpp" => universal_project::extract_cpp_semantic_ir(sources)?,
        "csharp" => universal_project::extract_csharp_semantic_ir(sources)?,
        "kotlin" => universal_project::extract_kotlin_semantic_ir(sources)?,
        "dart" => universal_project::extract_dart_semantic_ir(sources)?,
        "swift" => universal_project::extract_swift_semantic_ir(sources)?,
        "scala" => universal_project::extract_scala_semantic_ir(sources)?,
        "zig" => universal_project::extract_zig_semantic_ir(sources)?,
        "php" => universal_project::extract_php_semantic_ir(sources)?,
        "vbnet" => universal_project::extract_vbnet_semantic_ir(sources)?,
        "objective-c" => universal_project::extract_objc_semantic_ir(sources)?,
        _ => extract_typescript_semantic_ir(sources)?,
    };
    let digest = ir_digest(&ir).map_err(|error| {
        universal_project::ProjectError::Scan(format!("module IR could not be digested: {error}"))
    })?;
    // Memory bound for the cache. Sizing stays an estimate: serializing the whole
    // IR only to measure it cost more than extracting it (see docs/BENCHMARKS.md),
    // while the digest above is required for integrity and is streamed.
    let serialized_size = sources
        .iter()
        .map(|(_, bytes)| bytes.len())
        .sum::<usize>()
        .saturating_mul(IR_BYTES_PER_SOURCE_BYTE);
    if serialized_size > MAX_MODULE_IR_CACHE_BYTES {
        crate::CacheCounters::record(&MODULE_IR_COUNTERS.bypassed);
        return Ok((ir, "bypass-oversized"));
    }
    let mut entries = cache.lock().map_err(|_| {
        universal_project::ProjectError::Scan("module IR cache lock was poisoned".to_string())
    })?;
    let mut total_size = entries
        .iter()
        .map(|entry| entry.serialized_size)
        .sum::<usize>();
    while entries.len() >= MAX_MODULE_IR_CACHE_ENTRIES
        || total_size.saturating_add(serialized_size) > MAX_MODULE_IR_CACHE_BYTES
    {
        let Some(evicted) = entries.pop_front() else {
            break;
        };
        total_size = total_size.saturating_sub(evicted.serialized_size);
        crate::CacheCounters::record(&MODULE_IR_COUNTERS.evicted);
    }
    entries.push_back(ModuleIrCacheEntry {
        key,
        ir: ir.clone(),
        digest,
        serialized_size,
    });
    crate::CacheCounters::record(&MODULE_IR_COUNTERS.misses);
    Ok((ir, "miss"))
}

/// Per-file digests of one generated file set, in file order.
fn generated_file_digests(files: &[GeneratedFile]) -> Vec<String> {
    files
        .iter()
        .map(|file| sha256_hex(file.contents.as_bytes()))
        .collect()
}

/// Digest binding every generated path to its content digest.
fn generated_payload_digest(files: &[GeneratedFile], file_digests: &[String]) -> String {
    let mut hasher = Sha256::new();
    for (file, digest) in files.iter().zip(file_digests) {
        hasher.update(file.relative_path.as_bytes());
        hasher.update([0]);
        hasher.update(digest.as_bytes());
        hasher.update([0]);
    }
    hex::encode(hasher.finalize())
}

fn output_entry_size(files: &[GeneratedFile]) -> usize {
    files
        .iter()
        .map(|file| file.relative_path.len().saturating_add(file.contents.len()))
        .sum()
}

/// Looks up one target output and verifies its integrity before reuse.
///
/// The in-memory deque is the first level; a miss falls back to the persistent
/// on-disk cache. A hit requires the key to match, every per-file content digest
/// to match, and the payload digest to match. Anything else evicts the entry and
/// reports a miss.
fn module_output_cache_lookup(
    cache: &Mutex<VecDeque<ModuleOutputCacheEntry>>,
    counters: &crate::CacheCounters,
    key: &str,
    ir_digest: &str,
) -> Option<Vec<GeneratedFile>> {
    {
        let mut entries = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(position) = entries.iter().position(|entry| entry.key == key) {
            let entry = entries.remove(position)?;
            let intact = entry.ir_digest == ir_digest
                && entry.file_digests == generated_file_digests(&entry.files)
                && entry.payload_digest
                    == generated_payload_digest(&entry.files, &entry.file_digests);
            if intact {
                let files = entry.files.clone();
                entries.push_back(entry);
                crate::CacheCounters::record(&counters.hits);
                return Some(files);
            }
            crate::CacheCounters::record(&counters.corrupted);
        }
    }
    let files = module_output_disk_lookup(key, ir_digest)?;
    module_output_memory_insert(
        cache,
        counters,
        key.to_string(),
        ir_digest.to_string(),
        files.clone(),
    );
    Some(files)
}

/// Adds one verified entry to the bounded in-memory deque without counting it
/// as a cache miss (a disk hit already counted a hit).
fn module_output_memory_insert(
    cache: &Mutex<VecDeque<ModuleOutputCacheEntry>>,
    counters: &crate::CacheCounters,
    key: String,
    ir_digest: String,
    files: Vec<GeneratedFile>,
) {
    let serialized_size = output_entry_size(&files);
    if serialized_size > MAX_MODULE_OUTPUT_CACHE_BYTES {
        return;
    }
    let file_digests = generated_file_digests(&files);
    let payload_digest = generated_payload_digest(&files, &file_digests);
    let mut entries = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(position) = entries.iter().position(|entry| entry.key == key) {
        entries.remove(position);
    }
    let mut total_size = entries
        .iter()
        .map(|entry| entry.serialized_size)
        .sum::<usize>();
    while entries.len() >= MAX_MODULE_OUTPUT_CACHE_ENTRIES
        || total_size.saturating_add(serialized_size) > MAX_MODULE_OUTPUT_CACHE_BYTES
    {
        let Some(evicted) = entries.pop_front() else {
            break;
        };
        total_size = total_size.saturating_sub(evicted.serialized_size);
        crate::CacheCounters::record(&counters.evicted);
    }
    entries.push_back(ModuleOutputCacheEntry {
        key,
        ir_digest,
        files,
        file_digests,
        payload_digest,
        serialized_size,
    });
}

fn module_output_cache_store(
    cache: &Mutex<VecDeque<ModuleOutputCacheEntry>>,
    counters: &crate::CacheCounters,
    key: String,
    ir_digest: String,
    files: Vec<GeneratedFile>,
) {
    let serialized_size = output_entry_size(&files);
    if serialized_size > MAX_MODULE_OUTPUT_CACHE_BYTES {
        crate::CacheCounters::record(&counters.bypassed);
        return;
    }
    module_output_disk_store(&key, &ir_digest, &files);
    module_output_memory_insert(cache, counters, key, ir_digest, files);
    crate::CacheCounters::record(&counters.misses);
}

#[cfg(test)]
thread_local! {
    /// Per-test override of the persistent cache root, so unit tests never read
    /// or write the real user cache. Each test runs on its own thread.
    static MODULE_OUTPUT_DISK_ROOT_OVERRIDE: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn with_module_output_disk_root<T>(root: std::path::PathBuf, action: impl FnOnce() -> T) -> T {
    MODULE_OUTPUT_DISK_ROOT_OVERRIDE.with(|cell| *cell.borrow_mut() = Some(root));
    let result = action();
    MODULE_OUTPUT_DISK_ROOT_OVERRIDE.with(|cell| *cell.borrow_mut() = None);
    result
}

/// One entry of the persistent module-output cache as stored on disk.
#[derive(serde::Serialize, serde::Deserialize)]
struct ModuleOutputDiskEntry {
    schema_version: u32,
    key: String,
    ir_digest: String,
    file_digests: Vec<String>,
    payload_digest: String,
    files: Vec<ModuleOutputDiskFile>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ModuleOutputDiskFile {
    relative_path: String,
    contents: String,
}

/// Persistent cache root. It lives under the shared `UNIVERSAL` cache directory
/// so `universal cache clear` (which removes that directory) also clears it.
/// `None` means the shared directory is not private to this user, so the disk
/// cache is bypassed rather than trusting pre-created state.
fn module_output_disk_root() -> Option<std::path::PathBuf> {
    #[cfg(test)]
    if let Some(root) = MODULE_OUTPUT_DISK_ROOT_OVERRIDE.with(|cell| cell.borrow().clone()) {
        return Some(root);
    }
    crate::persistent_cache_root().map(|root| root.join("module-output"))
}

fn module_output_disk_entries_root() -> Option<std::path::PathBuf> {
    module_output_disk_root().map(|root| root.join("v1"))
}

fn module_output_disk_schema_path() -> Option<std::path::PathBuf> {
    module_output_disk_root().map(|root| root.join("schema.json"))
}

fn module_output_disk_schema_status() -> &'static str {
    let Some(path) = module_output_disk_schema_path() else {
        return "unavailable";
    };
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|value| {
                value
                    .get("schema_version")
                    .and_then(serde_json::Value::as_u64)
            }) {
            Some(version) if version == u64::from(MODULE_OUTPUT_DISK_SCHEMA_VERSION) => "current",
            Some(version) if version < u64::from(MODULE_OUTPUT_DISK_SCHEMA_VERSION) => "stale",
            Some(_) => "future",
            None => "unreadable",
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "missing",
        Err(_) => "unreadable",
    }
}

/// State of the persistent module-output cache on disk.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ModuleOutputDiskSnapshot {
    pub root: String,
    pub schema_version: u32,
    pub schema_status: String,
    pub entries: usize,
    pub bytes: u64,
    pub max_entries: usize,
    pub max_bytes: u64,
}

/// One entry of the persistent module-output cache.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ModuleOutputDiskEntryInfo {
    pub key: String,
    pub bytes: u64,
    pub modified_unix_seconds: u64,
}

/// Current state of the persistent module-output cache.
pub fn module_output_disk_snapshot() -> ModuleOutputDiskSnapshot {
    let entries = module_output_disk_entries_root()
        .map(|root| scan_module_output_disk_entries(&root))
        .unwrap_or_default();
    ModuleOutputDiskSnapshot {
        root: module_output_disk_root()
            .map(|root| root.to_string_lossy().into_owned())
            .unwrap_or_else(|| {
                "<unavailable: cache directory is not private to this user>".to_string()
            }),
        schema_version: MODULE_OUTPUT_DISK_SCHEMA_VERSION,
        schema_status: module_output_disk_schema_status().to_string(),
        entries: entries.len(),
        bytes: entries.iter().map(|entry| entry.1).sum(),
        max_entries: MAX_MODULE_OUTPUT_DISK_ENTRIES,
        max_bytes: MAX_MODULE_OUTPUT_DISK_BYTES,
    }
}

/// Persistent module-output entries in eviction order (oldest first).
pub fn module_output_disk_entries() -> Vec<ModuleOutputDiskEntryInfo> {
    module_output_disk_entries_root()
        .map(|root| scan_module_output_disk_entries(&root))
        .unwrap_or_default()
        .into_iter()
        .map(
            |(path, bytes, modified_unix_seconds)| ModuleOutputDiskEntryInfo {
                key: path
                    .file_stem()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                bytes,
                modified_unix_seconds,
            },
        )
        .collect()
}

/// Applies the on-disk schema policy. A missing marker initializes the current
/// version and keeps existing entries (each entry validates itself). A stale
/// marker discards the entries. A future or unreadable marker makes the disk
/// cache bypass itself rather than guessing at an unknown layout.
fn migrate_module_output_disk_schema() -> bool {
    let Some(root) = module_output_disk_root() else {
        return false;
    };
    let Some(schema_path) = module_output_disk_schema_path() else {
        return false;
    };
    match module_output_disk_schema_status() {
        "current" => true,
        "missing" => {
            let _ = fs::create_dir_all(&root);
            let bytes = serde_json::to_vec_pretty(&serde_json::json!({
                "schema_version": MODULE_OUTPUT_DISK_SCHEMA_VERSION,
                "description": "UNIVERSAL persistent module output cache schema"
            }))
            .unwrap_or_default();
            crate::write_cache_file_atomically(&schema_path, &bytes).is_ok()
        }
        "stale" => {
            let _ = fs::remove_dir_all(root.join("v1"));
            let bytes = serde_json::to_vec_pretty(&serde_json::json!({
                "schema_version": MODULE_OUTPUT_DISK_SCHEMA_VERSION,
                "description": "UNIVERSAL persistent module output cache schema"
            }))
            .unwrap_or_default();
            crate::write_cache_file_atomically(&schema_path, &bytes).is_ok()
        }
        _ => false,
    }
}

fn module_output_disk_entry_path(key: &str) -> Option<std::path::PathBuf> {
    module_output_disk_entries_root().map(|root| root.join(format!("{key}.json")))
}

/// Reads one disk entry and verifies every integrity digest before reuse.
fn module_output_disk_lookup(key: &str, ir_digest: &str) -> Option<Vec<GeneratedFile>> {
    let counters = &MODULE_OUTPUT_DISK_COUNTERS;
    if !migrate_module_output_disk_schema() {
        crate::CacheCounters::record(&counters.bypassed);
        return None;
    }
    let Some(path) = module_output_disk_entry_path(key) else {
        crate::CacheCounters::record(&counters.bypassed);
        return None;
    };
    let metadata = match fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => {
            crate::CacheCounters::record(&counters.corrupted);
            return None;
        }
    };
    if !metadata.is_file() || metadata.len() > MAX_MODULE_OUTPUT_DISK_ENTRY_BYTES {
        let _ = fs::remove_file(&path);
        crate::CacheCounters::record(&counters.corrupted);
        return None;
    }
    let Some(entry) = fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ModuleOutputDiskEntry>(&bytes).ok())
    else {
        let _ = fs::remove_file(&path);
        crate::CacheCounters::record(&counters.corrupted);
        return None;
    };
    let files = entry
        .files
        .into_iter()
        .map(|file| GeneratedFile {
            relative_path: file.relative_path,
            contents: file.contents,
        })
        .collect::<Vec<_>>();
    let intact = entry.schema_version == MODULE_OUTPUT_DISK_SCHEMA_VERSION
        && entry.key == key
        && entry.ir_digest == ir_digest
        && entry.file_digests == generated_file_digests(&files)
        && entry.payload_digest == generated_payload_digest(&files, &entry.file_digests)
        && validate_generated_files(&files).is_ok();
    if !intact {
        let _ = fs::remove_file(&path);
        crate::CacheCounters::record(&counters.corrupted);
        return None;
    }
    crate::CacheCounters::record(&counters.hits);
    Some(files)
}

/// Writes one disk entry atomically (temporary file, fsync, rename) and then
/// enforces the entry/byte bounds with oldest-first eviction.
fn module_output_disk_store(key: &str, ir_digest: &str, files: &[GeneratedFile]) {
    let counters = &MODULE_OUTPUT_DISK_COUNTERS;
    if output_entry_size(files) as u64 > MAX_MODULE_OUTPUT_DISK_ENTRY_BYTES {
        crate::CacheCounters::record(&counters.bypassed);
        return;
    }
    if !migrate_module_output_disk_schema() {
        crate::CacheCounters::record(&counters.bypassed);
        return;
    }
    let file_digests = generated_file_digests(files);
    let entry = ModuleOutputDiskEntry {
        schema_version: MODULE_OUTPUT_DISK_SCHEMA_VERSION,
        key: key.to_string(),
        ir_digest: ir_digest.to_string(),
        payload_digest: generated_payload_digest(files, &file_digests),
        file_digests,
        files: files
            .iter()
            .map(|file| ModuleOutputDiskFile {
                relative_path: file.relative_path.clone(),
                contents: file.contents.clone(),
            })
            .collect(),
    };
    let Ok(bytes) = serde_json::to_vec(&entry) else {
        crate::CacheCounters::record(&counters.corrupted);
        return;
    };
    if bytes.len() as u64 > MAX_MODULE_OUTPUT_DISK_ENTRY_BYTES {
        crate::CacheCounters::record(&counters.bypassed);
        return;
    }
    let Some(entries_root) = module_output_disk_entries_root() else {
        crate::CacheCounters::record(&counters.bypassed);
        return;
    };
    if fs::create_dir_all(&entries_root).is_err() {
        return;
    }
    let Some(destination) = module_output_disk_entry_path(key) else {
        return;
    };
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temporary = entries_root.join(format!("{key}.json.tmp-{}-{nonce}", std::process::id()));
    let written = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        file.sync_all()?;
        match fs::rename(&temporary, &destination) {
            Ok(()) => Ok(()),
            #[cfg(windows)]
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                fs::remove_file(&destination)?;
                fs::rename(&temporary, &destination)
            }
            Err(error) => Err(error),
        }
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
        return;
    }
    enforce_module_output_disk_bounds(&entries_root);
}

/// Bounded scan of disk entries: `(path, bytes, modified seconds)` oldest first.
fn scan_module_output_disk_entries(entries_root: &Path) -> Vec<(std::path::PathBuf, u64, u64)> {
    let mut entries = Vec::new();
    let Ok(directory) = fs::read_dir(entries_root) else {
        return entries;
    };
    for entry in directory
        .flatten()
        .take(MAX_MODULE_OUTPUT_DISK_SCAN_ENTRIES)
    {
        if !entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
        {
            continue;
        }
        let name = entry.file_name();
        if !name.to_string_lossy().ends_with(".json") {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_secs());
        entries.push((entry.path(), metadata.len(), modified));
    }
    entries.sort_by(|left, right| {
        left.2
            .cmp(&right.2)
            .then_with(|| left.0.file_name().cmp(&right.0.file_name()))
    });
    entries
}

/// Removes temporary files left by a crashed writer (older than one hour, so a
/// live writer's file is never touched).
fn cleanup_stale_module_output_disk_temporaries(entries_root: &Path) {
    let Ok(directory) = fs::read_dir(entries_root) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in directory
        .flatten()
        .take(MAX_MODULE_OUTPUT_DISK_SCAN_ENTRIES)
    {
        let name = entry.file_name();
        if !name.to_string_lossy().contains(".json.tmp-") {
            continue;
        }
        let stale = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age.as_secs() > 3600);
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn enforce_module_output_disk_bounds(entries_root: &Path) -> usize {
    cleanup_stale_module_output_disk_temporaries(entries_root);
    let mut entries = scan_module_output_disk_entries(entries_root);
    let mut total_bytes = entries.iter().map(|entry| entry.1).sum::<u64>();
    let mut removed = 0;
    while entries.len() > MAX_MODULE_OUTPUT_DISK_ENTRIES
        || total_bytes > MAX_MODULE_OUTPUT_DISK_BYTES
    {
        let Some((path, bytes, _)) = entries.first().cloned() else {
            break;
        };
        if fs::remove_file(&path).is_ok() {
            removed += 1;
            total_bytes = total_bytes.saturating_sub(bytes);
        }
        entries.remove(0);
    }
    if removed > 0 {
        for _ in 0..removed {
            crate::CacheCounters::record(&MODULE_OUTPUT_DISK_COUNTERS.evicted);
        }
    }
    removed
}

/// Digest of the per-target key material shared by whole-target and per-file
/// output keys.
///
/// Material: cache-key schema, compiler/IR/plugin-API environment, project name,
/// output strategy, IR schema/version, target role and configuration, and the
/// identity/version/bundle digest of every plugin that can influence output.
/// Source content is bound by the caller: the whole-target key adds the source
/// fingerprint and IR digest, while a per-file key adds that file's own
/// dependency-aware module input digest. Toolchain identity is deliberately
/// absent: generation is pure IR-to-text and never invokes a target toolchain,
/// so the output cannot depend on it.
fn module_output_base_digest(
    spec: &ArchitectureSpec,
    role: &str,
    target: &ModuleTarget,
    ir: &SemanticIr,
    plugin_identity: &serde_json::Value,
) -> Result<String, ApplicationError> {
    let material = serde_json::json!({
        "schema_version": MODULE_OUTPUT_CACHE_SCHEMA_VERSION,
        "environment": crate::cache_environment(),
        "project_name": spec.project_name,
        "output_strategy": spec.output_strategy,
        "ir_schema_version": ir.metadata.schema_version,
        "ir_version": ir.metadata.ir_version,
        "role": role,
        "target": target.target_id(),
        "target_spec": spec.targets.get(role),
        "plugins": plugin_identity,
    });
    let bytes = serde_json::to_vec(&material)
        .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
    Ok(sha256_hex(&bytes))
}

/// Key for one target's complete generated file set.
fn module_output_cache_key(
    spec: &ArchitectureSpec,
    role: &str,
    target: &ModuleTarget,
    ir: &SemanticIr,
    source_fingerprint: &str,
    ir_digest: &str,
    plugin_identity: &serde_json::Value,
) -> Result<String, ApplicationError> {
    let base = module_output_base_digest(spec, role, target, ir, plugin_identity)?;
    Ok(sha256_hex(
        format!("{base}\0{source_fingerprint}\0{ir_digest}").as_bytes(),
    ))
}

// ---------------------------------------------------------------------------
// Per-file incremental output reuse
// ---------------------------------------------------------------------------

/// In-memory per-file key layout. Bump when the material mixed into a key changes.
/// Version 3 invalidates entries generated while optional-value rendering was
/// context-insensitive.
const MODULE_FILE_CACHE_SCHEMA_VERSION: u32 = 3;
const MAX_MODULE_FILE_CACHE_ENTRIES: usize = 512;
const MAX_MODULE_FILE_CACHE_BYTES: usize = 32 * 1024 * 1024;
/// On-disk per-file entry layout. Bump when the stored entry shape changes.
const MODULE_FILE_DISK_SCHEMA_VERSION: u32 = 3;
const MAX_MODULE_FILE_DISK_ENTRIES: usize = 1024;
const MAX_MODULE_FILE_DISK_BYTES: u64 = 128 * 1024 * 1024;
const MAX_MODULE_FILE_DISK_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
const MAX_MODULE_FILE_DISK_SCAN_ENTRIES: usize = 20_000;

/// One reused generated file plus the digest that must still match its
/// contents before reuse.
struct ModuleFileCacheEntry {
    key: String,
    relative_path: String,
    contents: String,
    contents_digest: String,
    serialized_size: usize,
}

static MODULE_FILE_CACHE: OnceLock<Mutex<VecDeque<ModuleFileCacheEntry>>> = OnceLock::new();
static MODULE_FILE_COUNTERS: crate::CacheCounters = crate::CacheCounters::new();
/// Counters for the persistent level only; the in-memory row reports the rest.
static MODULE_FILE_DISK_COUNTERS: crate::CacheCounters = crate::CacheCounters::new();

fn module_file_cache() -> &'static Mutex<VecDeque<ModuleFileCacheEntry>> {
    MODULE_FILE_CACHE.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn module_file_entry_size(relative_path: &str, contents: &str) -> usize {
    relative_path.len().saturating_add(contents.len())
}

/// Adds one verified file to the bounded in-memory deque without counting it as
/// a cache miss (a disk hit or a corruption repair already counted its own).
fn module_file_memory_insert(key: String, relative_path: String, contents: String) {
    let serialized_size = module_file_entry_size(&relative_path, &contents);
    if serialized_size > MAX_MODULE_FILE_CACHE_BYTES {
        return;
    }
    let contents_digest = sha256_hex(contents.as_bytes());
    let mut entries = module_file_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(position) = entries.iter().position(|entry| entry.key == key) {
        entries.remove(position);
    }
    let mut total_size = entries
        .iter()
        .map(|entry| entry.serialized_size)
        .sum::<usize>();
    while entries.len() >= MAX_MODULE_FILE_CACHE_ENTRIES
        || total_size.saturating_add(serialized_size) > MAX_MODULE_FILE_CACHE_BYTES
    {
        let Some(evicted) = entries.pop_front() else {
            break;
        };
        total_size = total_size.saturating_sub(evicted.serialized_size);
        crate::CacheCounters::record(&MODULE_FILE_COUNTERS.evicted);
    }
    entries.push_back(ModuleFileCacheEntry {
        key,
        relative_path,
        contents,
        contents_digest,
        serialized_size,
    });
}

/// Looks up one generated file and verifies its path and content digest before
/// reuse. A corrupted entry is discarded, never returned.
fn module_file_cache_lookup(key: &str, relative_path: &str) -> Option<String> {
    {
        let mut entries = module_file_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(position) = entries.iter().position(|entry| entry.key == key) {
            let entry = entries.remove(position)?;
            let intact = entry.relative_path == relative_path
                && entry.contents_digest == sha256_hex(entry.contents.as_bytes());
            if intact {
                let contents = entry.contents.clone();
                entries.push_back(entry);
                crate::CacheCounters::record(&MODULE_FILE_COUNTERS.hits);
                return Some(contents);
            }
            crate::CacheCounters::record(&MODULE_FILE_COUNTERS.corrupted);
        }
    }
    let contents = module_file_disk_lookup(key, relative_path)?;
    module_file_memory_insert(key.to_string(), relative_path.to_string(), contents.clone());
    Some(contents)
}

fn module_file_cache_store(key: String, relative_path: String, contents: String) {
    if module_file_entry_size(&relative_path, &contents) > MAX_MODULE_FILE_CACHE_BYTES {
        crate::CacheCounters::record(&MODULE_FILE_COUNTERS.bypassed);
        return;
    }
    module_file_disk_store(&key, &relative_path, &contents);
    module_file_memory_insert(key, relative_path, contents);
    crate::CacheCounters::record(&MODULE_FILE_COUNTERS.misses);
}

/// Removes one file entry from both levels. Used when a backend emits a file the
/// incremental plan did not predict: the next run must regenerate the whole
/// target instead of trusting the plan's file set.
fn module_file_cache_invalidate(key: &str) {
    let mut entries = module_file_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    entries.retain(|entry| entry.key != key);
    if let Some(path) = module_file_disk_entry_path(key) {
        let _ = fs::remove_file(path);
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ModuleFileDiskEntry {
    schema_version: u32,
    key: String,
    relative_path: String,
    contents_digest: String,
    contents: String,
}

fn module_file_disk_root() -> Option<std::path::PathBuf> {
    module_output_disk_root().map(|root| root.join("files"))
}

fn module_file_disk_entries_root() -> Option<std::path::PathBuf> {
    module_file_disk_root().map(|root| root.join("v1"))
}

fn module_file_disk_schema_path() -> Option<std::path::PathBuf> {
    module_file_disk_root().map(|root| root.join("schema.json"))
}

fn module_file_disk_schema_status() -> &'static str {
    let Some(path) = module_file_disk_schema_path() else {
        return "unavailable";
    };
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .and_then(|value| {
                value
                    .get("schema_version")
                    .and_then(serde_json::Value::as_u64)
            }) {
            Some(version) if version == u64::from(MODULE_FILE_DISK_SCHEMA_VERSION) => "current",
            Some(version) if version < u64::from(MODULE_FILE_DISK_SCHEMA_VERSION) => "stale",
            Some(_) => "future",
            None => "unreadable",
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "missing",
        Err(_) => "unreadable",
    }
}

pub fn module_file_disk_snapshot() -> ModuleOutputDiskSnapshot {
    let entries = module_file_disk_entries_root()
        .map(|root| scan_module_file_disk_entries(&root))
        .unwrap_or_default();
    ModuleOutputDiskSnapshot {
        root: module_file_disk_root()
            .map(|root| root.to_string_lossy().into_owned())
            .unwrap_or_else(|| {
                "<unavailable: cache directory is not private to this user>".to_string()
            }),
        schema_version: MODULE_FILE_DISK_SCHEMA_VERSION,
        schema_status: module_file_disk_schema_status().to_string(),
        entries: entries.len(),
        bytes: entries.iter().map(|entry| entry.1).sum(),
        max_entries: MAX_MODULE_FILE_DISK_ENTRIES,
        max_bytes: MAX_MODULE_FILE_DISK_BYTES,
    }
}

/// Persistent per-file entries in eviction order (oldest first).
pub fn module_file_disk_entries() -> Vec<ModuleOutputDiskEntryInfo> {
    module_file_disk_entries_root()
        .map(|root| scan_module_file_disk_entries(&root))
        .unwrap_or_default()
        .into_iter()
        .map(
            |(path, bytes, modified_unix_seconds)| ModuleOutputDiskEntryInfo {
                key: path
                    .file_stem()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                bytes,
                modified_unix_seconds,
            },
        )
        .collect()
}

/// Applies the on-disk schema policy: missing initializes, stale discards,
/// future/unreadable bypasses rather than guessing at an unknown layout.
fn migrate_module_file_disk_schema() -> bool {
    let Some(root) = module_file_disk_root() else {
        return false;
    };
    let Some(schema_path) = module_file_disk_schema_path() else {
        return false;
    };
    let write_marker = || {
        let _ = fs::create_dir_all(&root);
        let bytes = serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": MODULE_FILE_DISK_SCHEMA_VERSION,
            "description": "UNIVERSAL persistent per-file module output cache schema"
        }))
        .unwrap_or_default();
        crate::write_cache_file_atomically(&schema_path, &bytes).is_ok()
    };
    match module_file_disk_schema_status() {
        "current" => true,
        "missing" => write_marker(),
        "stale" => {
            let _ = fs::remove_dir_all(root.join("v1"));
            write_marker()
        }
        _ => false,
    }
}

fn module_file_disk_entry_path(key: &str) -> Option<std::path::PathBuf> {
    module_file_disk_entries_root().map(|root| root.join(format!("{key}.json")))
}

fn module_file_disk_lookup(key: &str, relative_path: &str) -> Option<String> {
    let counters = &MODULE_FILE_DISK_COUNTERS;
    if !migrate_module_file_disk_schema() {
        crate::CacheCounters::record(&counters.bypassed);
        return None;
    }
    let Some(path) = module_file_disk_entry_path(key) else {
        crate::CacheCounters::record(&counters.bypassed);
        return None;
    };
    let metadata = match fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => {
            crate::CacheCounters::record(&counters.corrupted);
            return None;
        }
    };
    if !metadata.is_file() || metadata.len() > MAX_MODULE_FILE_DISK_ENTRY_BYTES {
        let _ = fs::remove_file(&path);
        crate::CacheCounters::record(&counters.corrupted);
        return None;
    }
    let Some(entry) = fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ModuleFileDiskEntry>(&bytes).ok())
    else {
        let _ = fs::remove_file(&path);
        crate::CacheCounters::record(&counters.corrupted);
        return None;
    };
    let intact = entry.schema_version == MODULE_FILE_DISK_SCHEMA_VERSION
        && entry.key == key
        && entry.relative_path == relative_path
        && entry.contents_digest == sha256_hex(entry.contents.as_bytes());
    if !intact {
        let _ = fs::remove_file(&path);
        crate::CacheCounters::record(&counters.corrupted);
        return None;
    }
    crate::CacheCounters::record(&counters.hits);
    Some(entry.contents)
}

fn module_file_disk_store(key: &str, relative_path: &str, contents: &str) {
    let counters = &MODULE_FILE_DISK_COUNTERS;
    if module_file_entry_size(relative_path, contents) as u64 > MAX_MODULE_FILE_DISK_ENTRY_BYTES {
        crate::CacheCounters::record(&counters.bypassed);
        return;
    }
    if !migrate_module_file_disk_schema() {
        crate::CacheCounters::record(&counters.bypassed);
        return;
    }
    let entry = ModuleFileDiskEntry {
        schema_version: MODULE_FILE_DISK_SCHEMA_VERSION,
        key: key.to_string(),
        relative_path: relative_path.to_string(),
        contents_digest: sha256_hex(contents.as_bytes()),
        contents: contents.to_string(),
    };
    let Ok(bytes) = serde_json::to_vec(&entry) else {
        crate::CacheCounters::record(&counters.corrupted);
        return;
    };
    if bytes.len() as u64 > MAX_MODULE_FILE_DISK_ENTRY_BYTES {
        crate::CacheCounters::record(&counters.bypassed);
        return;
    }
    let Some(entries_root) = module_file_disk_entries_root() else {
        crate::CacheCounters::record(&counters.bypassed);
        return;
    };
    if fs::create_dir_all(&entries_root).is_err() {
        return;
    }
    let Some(destination) = module_file_disk_entry_path(key) else {
        return;
    };
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temporary = entries_root.join(format!("{key}.json.tmp-{}-{nonce}", std::process::id()));
    let written = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        file.sync_all()?;
        match fs::rename(&temporary, &destination) {
            Ok(()) => Ok(()),
            #[cfg(windows)]
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                fs::remove_file(&destination)?;
                fs::rename(&temporary, &destination)
            }
            Err(error) => Err(error),
        }
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
        return;
    }
    enforce_module_file_disk_bounds(&entries_root);
}

/// Bounded scan of disk entries: `(path, bytes, modified seconds)` oldest first.
fn scan_module_file_disk_entries(entries_root: &Path) -> Vec<(std::path::PathBuf, u64, u64)> {
    let mut entries = Vec::new();
    let Ok(directory) = fs::read_dir(entries_root) else {
        return entries;
    };
    for entry in directory.flatten().take(MAX_MODULE_FILE_DISK_SCAN_ENTRIES) {
        if !entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
        {
            continue;
        }
        let name = entry.file_name();
        if !name.to_string_lossy().ends_with(".json") {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_secs());
        entries.push((entry.path(), metadata.len(), modified));
    }
    entries.sort_by(|left, right| {
        left.2
            .cmp(&right.2)
            .then_with(|| left.0.file_name().cmp(&right.0.file_name()))
    });
    entries
}

fn cleanup_stale_module_file_disk_temporaries(entries_root: &Path) {
    let Ok(directory) = fs::read_dir(entries_root) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in directory.flatten().take(MAX_MODULE_FILE_DISK_SCAN_ENTRIES) {
        let name = entry.file_name();
        if !name.to_string_lossy().contains(".json.tmp-") {
            continue;
        }
        let stale = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age.as_secs() > 3600);
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn enforce_module_file_disk_bounds(entries_root: &Path) -> usize {
    cleanup_stale_module_file_disk_temporaries(entries_root);
    let mut entries = scan_module_file_disk_entries(entries_root);
    let mut total_bytes = entries.iter().map(|entry| entry.1).sum::<u64>();
    let mut removed = 0;
    while entries.len() > MAX_MODULE_FILE_DISK_ENTRIES || total_bytes > MAX_MODULE_FILE_DISK_BYTES {
        let Some((path, bytes, _)) = entries.first().cloned() else {
            break;
        };
        if fs::remove_file(&path).is_ok() {
            removed += 1;
            total_bytes = total_bytes.saturating_sub(bytes);
        }
        entries.remove(0);
    }
    for _ in 0..removed {
        crate::CacheCounters::record(&MODULE_FILE_DISK_COUNTERS.evicted);
    }
    removed
}

/// Per-conversion identity shared by every per-file cache key.
struct ModuleFileKeyMaterial {
    /// Digest of everything that is not the per-file input: versions,
    /// environment identity, target configuration and plugin identity.
    base_digest: String,
    /// Whole-IR digest: the input of aggregate files and the fallback.
    ir_digest: String,
    /// Module name -> digest over its own content and every transitively
    /// referenced module's content.
    module_inputs: BTreeMap<String, String>,
}

impl ModuleFileKeyMaterial {
    /// A file's key binds its path, its owning module (or aggregate role) and
    /// that module's dependency-aware input digest.
    fn file_key(&self, relative_path: &str, owner: Option<&str>) -> String {
        let input = owner
            .and_then(|owner| self.module_inputs.get(owner).map(String::as_str))
            .unwrap_or(self.ir_digest.as_str());
        sha256_hex(
            format!(
                "{}\0{}\0{}\0{}",
                self.base_digest,
                relative_path,
                owner.unwrap_or("-"),
                input
            )
            .as_bytes(),
        )
    }
}

/// Dependency-aware module digests for per-file invalidation.
struct ModuleIncrementalIndex {
    /// Module name -> digest over its own content and every transitively
    /// referenced module's content.
    module_inputs: BTreeMap<String, String>,
}

/// Digests each module and folds in every module it transitively references
/// (through declarations' named type/expression references, which are exactly
/// the cross-module imports the backends emit). A changed module therefore
/// invalidates itself and every dependent file, while unrelated modules keep
/// their keys.
fn module_incremental_index(ir: &SemanticIr) -> Result<ModuleIncrementalIndex, ApplicationError> {
    let value = serde_json::to_value(ir)
        .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
    let metadata = serde_json::to_vec(value.get("metadata").unwrap_or(&serde_json::Value::Null))
        .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
    let mut module_digests = BTreeMap::new();
    for module in value
        .get("modules")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = module
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let bytes = serde_json::to_vec(module)
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
        let mut hasher = Sha256::new();
        hasher.update(&metadata);
        hasher.update([0]);
        hasher.update(&bytes);
        module_digests.insert(name, hex::encode(hasher.finalize()));
    }
    let symbols = module_symbols(ir);
    let mut direct = BTreeMap::<&str, BTreeSet<&str>>::new();
    for module in &ir.modules {
        let mut references = BTreeSet::new();
        for declaration in &module.declarations {
            collect_declaration_references(declaration, &mut references);
        }
        let dependencies = direct.entry(module.name.as_str()).or_default();
        for reference in references {
            if let Some((owner, _)) = symbols.get(&reference) {
                if owner != &module.name {
                    dependencies.insert(owner.as_str());
                }
            }
        }
    }
    let mut module_inputs = BTreeMap::new();
    for module in &ir.modules {
        let mut seen = BTreeSet::new();
        let mut stack = vec![module.name.as_str()];
        while let Some(current) = stack.pop() {
            if !seen.insert(current) {
                continue;
            }
            if let Some(dependencies) = direct.get(current) {
                stack.extend(dependencies.iter().copied());
            }
        }
        let mut hasher = Sha256::new();
        for name in seen {
            hasher.update(name.as_bytes());
            hasher.update([0]);
            hasher.update(module_digests.get(name).map(String::as_str).unwrap_or(""));
            hasher.update([0]);
        }
        module_inputs.insert(module.name.clone(), hex::encode(hasher.finalize()));
    }
    Ok(ModuleIncrementalIndex { module_inputs })
}

/// One generated file together with the cache key that identifies its content.
#[derive(Clone)]
struct PlannedOutputFile {
    relative_path: String,
    key: String,
    /// Module whose declarations the file emits; `None` for aggregate files
    /// (package markers, module roots) that depend on the whole IR.
    owner: Option<String>,
}

/// Reuse state of one target before generation.
enum TargetOutputCache {
    /// Per-file reuse for a target whose file set is derived from the IR.
    Planned {
        planned: Vec<PlannedOutputFile>,
        cached: Vec<Option<String>>,
        /// Modules whose file missed; only those are regenerated.
        missing_owners: BTreeSet<String>,
        hits: usize,
    },
    /// Whole-target reuse for backends whose file set is only known after
    /// generation (Go and process-isolated plugin backends).
    Whole { cached: Option<Vec<GeneratedFile>> },
}

/// One target's generation outcome.
enum GeneratedTarget {
    Reused(Vec<GeneratedFile>),
    Generated(Vec<GeneratedFile>),
}

/// Derives the complete file set of a target from the IR without running the
/// backend, in the exact order the backend emits it. Only the built-in Python
/// and Rust module targets are planned; other backends keep whole-target reuse
/// because their file set is not derivable here.
fn plan_target_outputs(
    target: &ModuleTarget,
    ir: &SemanticIr,
    material: &ModuleFileKeyMaterial,
) -> Result<Option<Vec<PlannedOutputFile>>, ApplicationError> {
    let module_paths = |extension: &str| -> Result<BTreeMap<String, String>, ApplicationError> {
        ir.modules
            .iter()
            .map(|module| {
                module_relative_path(&module.name, extension)
                    .map(|path| (module.name.clone(), path))
                    .map_err(|error| ApplicationError::Unsupported(error.to_string()))
            })
            .collect()
    };
    let missing_path =
        |name: &str| ApplicationError::Unsupported(format!("module `{name}` has no target path"));
    match target {
        ModuleTarget::PythonDataclasses => {
            let paths = module_paths("py")?;
            let mut packages = BTreeSet::new();
            packages.insert("__init__.py".to_string());
            for path in paths.values() {
                let components = path.split('/').collect::<Vec<_>>();
                for depth in 1..components.len() {
                    packages.insert(format!("{}/__init__.py", components[..depth].join("/")));
                }
            }
            let mut files = packages
                .into_iter()
                .map(|package| {
                    let relative_path = format!("backend/{package}");
                    let key = material.file_key(&relative_path, None);
                    PlannedOutputFile {
                        relative_path,
                        key,
                        owner: None,
                    }
                })
                .collect::<Vec<_>>();
            for module in &ir.modules {
                let path = paths
                    .get(&module.name)
                    .ok_or_else(|| missing_path(&module.name))?;
                let relative_path = format!("backend/{path}");
                files.push(PlannedOutputFile {
                    key: material.file_key(&relative_path, Some(&module.name)),
                    relative_path,
                    owner: Some(module.name.clone()),
                });
            }
            Ok(Some(files))
        }
        ModuleTarget::RustModule => {
            let paths = module_paths("rs")?;
            let relative_path = "backend/lib.rs".to_string();
            let mut files = vec![PlannedOutputFile {
                key: material.file_key(&relative_path, None),
                relative_path,
                owner: None,
            }];
            for module in &ir.modules {
                let path = paths
                    .get(&module.name)
                    .ok_or_else(|| missing_path(&module.name))?;
                let relative_path = format!("backend/{path}");
                files.push(PlannedOutputFile {
                    key: material.file_key(&relative_path, Some(&module.name)),
                    relative_path,
                    owner: Some(module.name.clone()),
                });
            }
            Ok(Some(files))
        }
        ModuleTarget::GoModule | ModuleTarget::External(_) => Ok(None),
    }
}

/// Generates (or fully reuses) one target according to its cache state.
fn generate_target_output(
    target: &ModuleTarget,
    ir: &SemanticIr,
    external: Option<&dyn ExternalBackend>,
    cache: &TargetOutputCache,
) -> Result<GeneratedTarget, PluginError> {
    match cache {
        TargetOutputCache::Planned {
            planned,
            cached,
            hits,
            ..
        } if *hits == planned.len() => Ok(GeneratedTarget::Reused(
            planned
                .iter()
                .zip(cached)
                .map(|(file, contents)| GeneratedFile {
                    relative_path: file.relative_path.clone(),
                    contents: contents.clone().unwrap_or_default(),
                })
                .collect(),
        )),
        TargetOutputCache::Planned { missing_owners, .. } => {
            generate_module_files(target, ir, external, Some(missing_owners))
                .map(GeneratedTarget::Generated)
        }
        TargetOutputCache::Whole {
            cached: Some(files),
        } => Ok(GeneratedTarget::Reused(files.clone())),
        TargetOutputCache::Whole { cached: None } => {
            generate_module_files(target, ir, external, None).map(GeneratedTarget::Generated)
        }
    }
}

/// Combines fresh backend output with already-reused files, in plan order.
///
/// Every planned file is accounted for: reused files come from the cache,
/// regenerated files replace the cache entry, and a cached entry that disagrees
/// with fresh generation for the same key is treated as corrupted (the fresh
/// contents win and the entry is repaired). A file the plan expects but the
/// backend did not emit is an internal inconsistency and fails loudly.
fn assemble_planned_output(
    planned: &[PlannedOutputFile],
    cached: &[Option<String>],
    mut generated: Vec<GeneratedFile>,
    file_statuses: &mut Vec<String>,
) -> Result<Vec<GeneratedFile>, ApplicationError> {
    let mut files = Vec::with_capacity(planned.len());
    for (index, file) in planned.iter().enumerate() {
        let position = generated
            .iter()
            .position(|generated| generated.relative_path == file.relative_path);
        let fresh = position.map(|position| generated.remove(position));
        match (cached[index].as_deref(), fresh) {
            (Some(cached), Some(fresh)) => {
                if cached == fresh.contents {
                    files.push(GeneratedFile {
                        relative_path: file.relative_path.clone(),
                        contents: cached.to_string(),
                    });
                    file_statuses.push(format!("{}:hit", file.relative_path));
                } else {
                    // Never publish contents a key claims are current when the
                    // backend just produced something else.
                    crate::CacheCounters::record(&MODULE_FILE_COUNTERS.corrupted);
                    module_file_disk_store(&file.key, &file.relative_path, &fresh.contents);
                    module_file_memory_insert(
                        file.key.clone(),
                        file.relative_path.clone(),
                        fresh.contents.clone(),
                    );
                    files.push(fresh);
                    file_statuses.push(format!("{}:regenerated", file.relative_path));
                }
            }
            (Some(cached), None) => {
                files.push(GeneratedFile {
                    relative_path: file.relative_path.clone(),
                    contents: cached.to_string(),
                });
                file_statuses.push(format!("{}:hit", file.relative_path));
            }
            (None, Some(fresh)) => {
                module_file_cache_store(
                    file.key.clone(),
                    file.relative_path.clone(),
                    fresh.contents.clone(),
                );
                files.push(fresh);
                file_statuses.push(format!("{}:miss", file.relative_path));
            }
            (None, None) => {
                return Err(ApplicationError::Unsupported(format!(
                    "backend did not generate `{}`, which the incremental output plan expects",
                    file.relative_path
                )));
            }
        }
    }
    if !generated.is_empty() {
        // A backend emitted files the plan did not predict. Keep them, but drop
        // every planned entry so the next run regenerates the whole target
        // instead of a fast-path hit that would silently omit these files.
        for file in planned {
            module_file_cache_invalidate(&file.key);
        }
        for fresh in generated {
            file_statuses.push(format!("{}:unplanned-miss", fresh.relative_path));
            files.push(fresh);
        }
    }
    Ok(files)
}

impl ModuleTarget {
    pub fn from_spec(spec: &ArchitectureSpec) -> Option<Self> {
        if spec.mode != "convert" || spec.targets.len() != 1 {
            return None;
        }
        Self::from_target(spec.targets.get("backend")?)
    }

    fn from_target(target: &TargetSpec) -> Option<Self> {
        if let Some(framework) = target.framework.as_deref() {
            if let Some(plugin_id) = framework.strip_prefix("plugin:") {
                let valid = !plugin_id.is_empty()
                    && plugin_id.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    });
                return valid.then(|| Self::External(plugin_id.to_string()));
            }
        }
        if target.language.eq_ignore_ascii_case("python")
            && target
                .framework
                .as_deref()
                .is_some_and(|framework| framework.eq_ignore_ascii_case("dataclasses"))
            && target
                .platform
                .as_deref()
                .is_none_or(|platform| platform.eq_ignore_ascii_case("server"))
        {
            return Some(Self::PythonDataclasses);
        }
        if target.language.eq_ignore_ascii_case("rust")
            && target
                .framework
                .as_deref()
                .is_some_and(|framework| framework.eq_ignore_ascii_case("module"))
            && target
                .platform
                .as_deref()
                .is_none_or(|platform| platform.eq_ignore_ascii_case("library"))
        {
            return Some(Self::RustModule);
        }
        if target.language.eq_ignore_ascii_case("go")
            && target
                .framework
                .as_deref()
                .is_some_and(|framework| framework.eq_ignore_ascii_case("module"))
            && target
                .platform
                .as_deref()
                .is_none_or(|platform| platform.eq_ignore_ascii_case("library"))
        {
            return Some(Self::GoModule);
        }
        None
    }

    /// Generalize the module target list to any positive number of independently
    /// configured outputs from a version-2 conversion specification.
    pub fn targets_from_conversion_spec(spec: &ConversionSpec) -> Option<Vec<(String, Self)>> {
        if spec.mode != "convert" || spec.outputs.is_empty() {
            return None;
        }
        spec.outputs
            .iter()
            .map(|output| {
                let target = TargetSpec {
                    language: output.language.clone(),
                    framework: output.framework.clone(),
                    platform: output.platform.clone(),
                };
                Some((output.directory.clone(), Self::from_target(&target)?))
            })
            .collect()
    }

    fn targets_from_spec(spec: &ArchitectureSpec) -> Option<Vec<(String, Self)>> {
        if spec.mode != "convert"
            || !(1..=2).contains(&spec.targets.len())
            || !spec.targets.contains_key("backend")
            || spec
                .targets
                .keys()
                .any(|role| !matches!(role.as_str(), "backend" | "shared"))
        {
            return None;
        }
        let targets = spec
            .targets
            .iter()
            .map(|(role, target)| Some((role.clone(), Self::from_target(target)?)))
            .collect::<Option<Vec<_>>>()?;
        if targets.len() == 2 && targets[0].0 != "backend" {
            return None;
        }
        Some(targets)
    }

    fn target_id(&self) -> &str {
        match self {
            Self::PythonDataclasses => "python-dataclasses",
            Self::RustModule => "rust-module",
            Self::GoModule => "go-module",
            Self::External(id) => id,
        }
    }
}

/// Marker key recording that a declaration has boolean type. This keeps the
/// boolean set inside the existing name map instead of threading a second map
/// through every lowering function.
fn boolean_marker(declaration_id: &str) -> String {
    format!("@bool:{declaration_id}")
}

fn is_boolean_type(ty: &TypeRef) -> bool {
    matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Boolean))
}

/// A literal negative index (`xs[-1]`), written either as negation or as a negative literal.
pub(crate) fn is_negative_index(index: &Expression) -> bool {
    match &index.kind {
        ExpressionKind::Unary {
            operator: universal_core::UnaryOperator::Negate,
            ..
        } => true,
        ExpressionKind::Literal {
            value: LiteralValue::Integer(v) | LiteralValue::Float(v),
        } => v.starts_with('-'),
        _ => false,
    }
}

fn is_unit_literal(expression: &Expression) -> bool {
    matches!(
        expression.kind,
        ExpressionKind::Literal {
            value: LiteralValue::Unit
        }
    )
}

fn record_boolean(names: &mut BTreeMap<String, String>, id: &str) {
    names.insert(boolean_marker(id), String::new());
}

/// Records what Rust codegen cannot infer from a bare identifier: whether it holds a
/// `String` (so `+` concatenates) and whether it is non-`Copy` (so passing it by value
/// must clone, as the source language would keep using it).
fn record_value_kind(names: &mut BTreeMap<String, String>, id: &str, ty: &TypeRef) {
    if matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::String)) {
        names.insert(format!("@str:{id}"), String::new());
    }
    if matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Integer)) {
        names.insert(format!("@int:{id}"), String::new());
    }
    if matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::Float)) {
        names.insert(format!("@float:{id}"), String::new());
    }
    if matches!(ty.kind, TypeRefKind::Optional(_)) {
        names.insert(format!("@opt:{id}"), String::new());
    }
    if matches!(ty.kind, TypeRefKind::Map { .. }) {
        names.insert(format!("@map:{id}"), String::new());
    }
    if matches!(ty.kind, TypeRefKind::Set(_)) {
        names.insert(format!("@set:{id}"), String::new());
    }
    if let TypeRefKind::Array(element) = &ty.kind {
        // Iterating a `Vec` by value moves it; Python/TypeScript loops leave the
        // collection usable afterwards. Elements that are `Copy` (numbers,
        // booleans) or immutable `String`s can be iterated by reference without
        // changing behavior, so those loops never move the collection.
        if matches!(element.kind, TypeRefKind::Primitive(PrimitiveType::String)) {
            names.insert(format!("@iter_clone:{id}"), String::new());
        } else if is_rust_copy_field(element, names) {
            names.insert(format!("@iter_copy:{id}"), String::new());
        }
    }
    if !is_rust_copy_field(ty, names) {
        names.insert(format!("@nc:{id}"), String::new());
    }
}

/// True when the expression is statically an integer: an integer literal,
/// an integer-typed binding, or arithmetic over them. Used to decide whether
/// `/` needs Python's zero-division check (Rust float division would yield
/// infinity where Python raises).
fn is_integer_expression(expression: &Expression, names: &BTreeMap<String, String>) -> bool {
    match &expression.kind {
        ExpressionKind::Literal {
            value: LiteralValue::Integer(_),
        } => true,
        ExpressionKind::Identifier { declaration_id } => {
            names.contains_key(&format!("@int:{declaration_id}"))
        }
        ExpressionKind::Unary {
            operator: universal_core::UnaryOperator::Negate,
            operand,
        } => is_integer_expression(operand, names),
        ExpressionKind::Binary {
            operator: BinaryOperator::Add | BinaryOperator::Subtract | BinaryOperator::Multiply,
            left,
            right,
        } => is_integer_expression(left, names) && is_integer_expression(right, names),
        _ => false,
    }
}

fn declaration_names(ir: &SemanticIr) -> BTreeMap<String, String> {
    let mut names = BTreeMap::new();
    for module in &ir.modules {
        for declaration in &module.declarations {
            names.insert(declaration.id.clone(), declaration.name.clone());
            match &declaration.kind {
                DeclarationKind::Function(function) => {
                    for type_parameter in &function.type_parameters {
                        names.insert(type_parameter.id.clone(), type_parameter.name.clone());
                    }
                    if is_boolean_type(&function.return_type) {
                        record_boolean(&mut names, &declaration.id);
                    }
                    record_value_kind(&mut names, &declaration.id, &function.return_type);
                    for parameter in &function.parameters {
                        names.insert(
                            parameter.id.clone(),
                            if parameter.name == "this" {
                                "self".to_string()
                            } else {
                                parameter.name.clone()
                            },
                        );
                        if is_boolean_type(&parameter.ty) {
                            record_boolean(&mut names, &parameter.id);
                        }
                        record_value_kind(&mut names, &parameter.id, &parameter.ty);
                    }
                    if let Some(body) = &function.body {
                        collect_statement_names(body, &mut names);
                    }
                }
                DeclarationKind::Type(ty) => match &ty.definition {
                    TypeDefinition::Struct { fields } => {
                        for field in fields {
                            names.insert(field.id.clone(), field.name.clone());
                            if is_boolean_type(&field.ty) {
                                record_boolean(&mut names, &field.id);
                            }
                            record_value_kind(&mut names, &field.id, &field.ty);
                        }
                    }
                    TypeDefinition::Enum { variants } => {
                        // Marks the id as an enum so `Enum.Variant` renders as a path.
                        names.insert(format!("{}#enum", declaration.id), String::new());
                        for variant in variants {
                            for field in &variant.fields {
                                names.insert(field.id.clone(), field.name.clone());
                                if is_boolean_type(&field.ty) {
                                    record_boolean(&mut names, &field.id);
                                }
                                record_value_kind(&mut names, &field.id, &field.ty);
                            }
                        }
                    }
                    TypeDefinition::Alias { .. } => {}
                },
                DeclarationKind::Class(class) => {
                    for type_parameter in &class.type_parameters {
                        names.insert(type_parameter.id.clone(), type_parameter.name.clone());
                    }
                    for member in &class.members {
                        names.insert(member.id.clone(), member.name.clone());
                        match &member.kind {
                            ClassMemberKind::Field { ty, .. } => {
                                if is_boolean_type(ty) {
                                    record_boolean(&mut names, &member.id);
                                }
                                record_value_kind(&mut names, &member.id, ty);
                                if !is_rust_copy_field(ty, &names) {
                                    names
                                        .insert(format!("#noncopy:{}", member.name), String::new());
                                }
                                if matches!(ty.kind, TypeRefKind::Primitive(PrimitiveType::String))
                                {
                                    names.insert(
                                        format!("#strfield:{}", member.name),
                                        String::new(),
                                    );
                                }
                            }
                            ClassMemberKind::Method(function)
                            | ClassMemberKind::Constructor(function) => {
                                for parameter in &function.parameters {
                                    names.insert(
                                        parameter.id.clone(),
                                        if parameter.name == "this" {
                                            "self".to_string()
                                        } else {
                                            parameter.name.clone()
                                        },
                                    );
                                    if is_boolean_type(&parameter.ty) {
                                        record_boolean(&mut names, &parameter.id);
                                    }
                                    record_value_kind(&mut names, &parameter.id, &parameter.ty);
                                }
                                if let Some(body) = &function.body {
                                    collect_statement_names(body, &mut names);
                                }
                            }
                        }
                    }
                }
                DeclarationKind::Interface(interface) => {
                    for type_parameter in &interface.type_parameters {
                        names.insert(type_parameter.id.clone(), type_parameter.name.clone());
                    }
                    if !interface.type_parameters.is_empty() {
                        names.insert(
                            format!("{}#typeparams", declaration.id),
                            interface
                                .type_parameters
                                .iter()
                                .map(|parameter| parameter.id.as_str())
                                .collect::<Vec<_>>()
                                .join(","),
                        );
                    }
                    let mut method_names = Vec::new();
                    for member in &interface.members {
                        names.insert(member.id.clone(), member.name.clone());
                        method_names.push(member.name.clone());
                        if let ClassMemberKind::Method(function) = &member.kind {
                            for parameter in &function.parameters {
                                names.insert(parameter.id.clone(), parameter.name.clone());
                            }
                        }
                    }
                    names.insert(
                        format!("{}#methods", declaration.id),
                        method_names.join(","),
                    );
                    names.insert(
                        format!("{}#extends", declaration.id),
                        interface.extends.join(","),
                    );
                }
                DeclarationKind::Variable(_) => {}
            }
        }
    }
    names
}

fn collect_statement_names(statement: &Statement, names: &mut BTreeMap<String, String>) {
    match &statement.kind {
        StatementKind::Block { statements } => {
            for statement in statements {
                collect_statement_names(statement, names);
            }
        }
        StatementKind::Let { binding, .. } => {
            names.insert(binding.id.clone(), binding.name.clone());
            if !binding.mutable {
                names.insert(format!("@immutable:{}", binding.id), String::new());
            }
            if binding.ty.as_ref().is_some_and(is_boolean_type) {
                record_boolean(names, &binding.id);
            }
            if let Some(ty) = &binding.ty {
                record_value_kind(names, &binding.id, ty);
            }
        }
        StatementKind::Expression { .. } | StatementKind::Return { .. } => {}
        StatementKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            collect_statement_names(then_branch, names);
            if let Some(branch) = else_branch {
                collect_statement_names(branch, names);
            }
        }
        StatementKind::While { body, .. } => collect_statement_names(body, names),
        StatementKind::Assignment { .. } => {}
        StatementKind::For {
            initializer, body, ..
        } => {
            if let Some(initializer) = initializer {
                collect_statement_names(initializer, names);
            }
            collect_statement_names(body, names);
        }
        StatementKind::ForEach { binding, body, .. } => {
            names.insert(binding.id.clone(), binding.name.clone());
            if binding.ty.as_ref().is_some_and(is_boolean_type) {
                record_boolean(names, &binding.id);
            }
            if let Some(ty) = &binding.ty {
                record_value_kind(names, &binding.id, ty);
            }
            collect_statement_names(body, names);
        }
        StatementKind::Throw { .. } => {}
        StatementKind::Try {
            body,
            catch,
            finally,
        } => {
            collect_statement_names(body, names);
            if let Some(catch) = catch {
                if let Some(binding) = &catch.binding {
                    names.insert(binding.id.clone(), binding.name.clone());
                }
                collect_statement_names(&catch.body, names);
            }
            if let Some(finally) = finally {
                collect_statement_names(finally, names);
            }
        }
        StatementKind::Switch { cases, .. } => {
            for case in cases {
                for statement in &case.statements {
                    collect_statement_names(statement, names);
                }
            }
        }
        StatementKind::Break | StatementKind::Continue => {}
    }
}

fn python_type(ty: &TypeRef, names: &BTreeMap<String, String>) -> Option<String> {
    Some(match &ty.kind {
        TypeRefKind::Primitive(PrimitiveType::String) => "str".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Float) => "float".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Integer) => "int".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Boolean) => "bool".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Unit) => "None".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Bytes) => "bytes".to_string(),
        TypeRefKind::Named(id) => names.get(id)?.clone(),
        TypeRefKind::Array(inner) => format!("list[{}]", python_type(inner, names)?),
        TypeRefKind::Optional(inner) => format!("{} | None", python_type(inner, names)?),
        TypeRefKind::Union(variants) => variants
            .iter()
            .map(|variant| python_type(variant, names))
            .collect::<Option<Vec<_>>>()?
            .join(" | "),
        TypeRefKind::Generic { base, arguments } => format!(
            "{}[{}]",
            python_type(base, names)?,
            arguments
                .iter()
                .map(|argument| python_type(argument, names))
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        ),
        TypeRefKind::Map { key, value } => format!(
            "dict[{}, {}]",
            python_type(key, names)?,
            python_type(value, names)?
        ),
        TypeRefKind::Set(element) => format!("set[{}]", python_type(element, names)?),
        TypeRefKind::Tuple(_) | TypeRefKind::Intersection(_) | TypeRefKind::Function { .. } => {
            return None
        }
    })
}

/// Resolves interface bounds of a type parameter to their names. Anything that is not an
/// emitted interface (a class, an alias) cannot be a Rust trait bound or a Protocol bound.
fn bound_names(
    parameter: &universal_core::TypeParameter,
    names: &BTreeMap<String, String>,
) -> Result<Vec<String>, PluginError> {
    parameter
        .bounds
        .iter()
        .map(|id| {
            if !names.contains_key(&format!("{id}#methods")) {
                return Err(PluginError::Unsupported(format!(
                    "type parameter `{}` is constrained by a declaration that is not an interface",
                    parameter.name
                )));
            }
            names.get(id).cloned().ok_or_else(|| {
                PluginError::Unsupported(format!(
                    "unresolved constraint on type parameter `{}`",
                    parameter.name
                ))
            })
        })
        .collect()
}

fn python_type_var(
    parameter: &universal_core::TypeParameter,
    names: &BTreeMap<String, String>,
) -> Result<String, PluginError> {
    let bounds = bound_names(parameter, names)?;
    match bounds.as_slice() {
        [] => Ok(format!("{0} = TypeVar(\"{0}\")", parameter.name)),
        [single] => Ok(format!(
            "{0} = TypeVar(\"{0}\", bound=\"{single}\")",
            parameter.name
        )),
        _ => Err(PluginError::Unsupported(format!(
            "Python cannot express several bounds on `{}`",
            parameter.name
        ))),
    }
}

/// Rust bounds must name a trait with its type arguments. The IR records a
/// bound as a declaration ID only, so a bound on a generic interface cannot be
/// rendered honestly and is refused instead of emitting `T: Sized` for
/// `trait Sized<T>` (which does not compile).
fn rust_bound_names(
    parameter: &universal_core::TypeParameter,
    names: &BTreeMap<String, String>,
) -> Result<Vec<String>, PluginError> {
    for id in &parameter.bounds {
        if names.contains_key(&format!("{id}#typeparams")) {
            return Err(PluginError::Unsupported(format!(
                "type parameter `{}` is bounded by generic interface `{}`; the IR records the bound without its type arguments, so no compiling Rust trait bound can be named",
                parameter.name,
                names.get(id).map(String::as_str).unwrap_or(id)
            )));
        }
    }
    bound_names(parameter, names)
}

fn rust_bounded(
    parameter: &universal_core::TypeParameter,
    names: &BTreeMap<String, String>,
    extra: &[&str],
) -> Result<String, PluginError> {
    let mut parts = extra
        .iter()
        .map(|part| part.to_string())
        .collect::<Vec<_>>();
    parts.extend(rust_bound_names(parameter, names)?);
    Ok(if parts.is_empty() {
        parameter.name.clone()
    } else {
        format!("{}: {}", parameter.name, parts.join(" + "))
    })
}

/// Rust `HashMap`/`HashSet` require `Eq + Hash` keys/elements. Only primitives
/// that satisfy that are mapped; `f64` (and user types without `Hash`) would
/// produce code that cannot compile at the first insert or lookup.
fn is_rust_hashable(ty: &TypeRef) -> bool {
    matches!(
        &ty.kind,
        TypeRefKind::Primitive(
            PrimitiveType::String
                | PrimitiveType::Integer
                | PrimitiveType::Boolean
                | PrimitiveType::Unit
        )
    )
}

fn rust_parameter_type(ty: &TypeRef, names: &BTreeMap<String, String>) -> Option<String> {
    match &ty.kind {
        TypeRefKind::Named(id) if names.contains_key(&format!("{id}#methods")) => {
            return Some(format!("impl {}", names.get(id)?));
        }
        // A parameterized interface is still a trait: `impl Sized<String>` keeps
        // the instantiation visible in argument position.
        TypeRefKind::Generic { base, arguments } => {
            if let TypeRefKind::Named(id) = &base.kind {
                if names.contains_key(&format!("{id}#methods")) {
                    return Some(format!(
                        "impl {}<{}>",
                        names.get(id)?,
                        arguments
                            .iter()
                            .map(|argument| rust_type(argument, names))
                            .collect::<Option<Vec<_>>>()?
                            .join(", ")
                    ));
                }
            }
        }
        _ => {}
    }
    rust_type(ty, names)
}

fn rust_type(ty: &TypeRef, names: &BTreeMap<String, String>) -> Option<String> {
    Some(match &ty.kind {
        TypeRefKind::Primitive(PrimitiveType::String) => "String".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Float) => "f64".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Integer) => "i64".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Boolean) => "bool".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Unit) => "()".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Bytes) => "Vec<u8>".to_string(),
        // A trait is not a sized type: it may only appear as `impl Trait` in a parameter
        // (see `rust_parameter_type`); fields, locals and returns are refused.
        TypeRefKind::Named(id) if names.contains_key(&format!("{id}#methods")) => return None,
        TypeRefKind::Named(id) => names.get(id)?.clone(),
        TypeRefKind::Array(inner) => format!("Vec<{}>", rust_type(inner, names)?),
        TypeRefKind::Optional(inner) => format!("Option<{}>", rust_type(inner, names)?),
        TypeRefKind::Tuple(items) => format!(
            "({})",
            items
                .iter()
                .map(|item| rust_type(item, names))
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        ),
        TypeRefKind::Generic { base, arguments } => format!(
            "{}<{}>",
            rust_type(base, names)?,
            arguments
                .iter()
                .map(|argument| rust_type(argument, names))
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        ),
        TypeRefKind::Map { key, value } => {
            if !is_rust_hashable(key) {
                return None;
            }
            format!(
                "std::collections::HashMap<{}, {}>",
                rust_type(key, names)?,
                rust_type(value, names)?
            )
        }
        TypeRefKind::Set(element) => {
            if !is_rust_hashable(element) {
                return None;
            }
            format!("std::collections::HashSet<{}>", rust_type(element, names)?)
        }
        TypeRefKind::Union(_) | TypeRefKind::Intersection(_) | TypeRefKind::Function { .. } => {
            return None
        }
    })
}

fn python_expression(expression: &Expression, names: &BTreeMap<String, String>) -> Option<String> {
    Some(match &expression.kind {
        ExpressionKind::Literal { value } => match value {
            LiteralValue::Unit => "None".to_string(),
            LiteralValue::Boolean(value) => if *value { "True" } else { "False" }.to_string(),
            LiteralValue::Integer(value) | LiteralValue::Float(value) => value.clone(),
            LiteralValue::String(value) => serde_json::to_string(value).ok()?,
        },
        ExpressionKind::Identifier { declaration_id } => names.get(declaration_id)?.clone(),
        ExpressionKind::Call { callee, arguments } => format!(
            "{}({})",
            python_expression(callee, names)?,
            arguments
                .iter()
                .map(|argument| python_expression(argument, names))
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        ),
        ExpressionKind::Binary {
            operator: operator @ (BinaryOperator::Equal | BinaryOperator::NotEqual),
            left,
            right,
        } if is_unit_literal(left) != is_unit_literal(right) => {
            let operand = if is_unit_literal(right) { left } else { right };
            format!(
                "({} {} None)",
                python_expression(operand, names)?,
                if matches!(operator, BinaryOperator::Equal) {
                    "is"
                } else {
                    "is not"
                }
            )
        }
        ExpressionKind::Binary {
            operator,
            left,
            right,
        } => format!(
            "({} {} {})",
            python_expression(left, names)?,
            match operator {
                BinaryOperator::Add => "+",
                BinaryOperator::Subtract => "-",
                BinaryOperator::Multiply => "*",
                // JavaScript numbers are IEEE doubles: a zero divisor yields
                // Infinity/NaN instead of raising. Python raises, so TypeScript
                // and JavaScript sources go through a generated helper that
                // reproduces the IEEE result. Python/Go sources keep native `/`
                // (Python raises; Go integer division panics).
                BinaryOperator::Divide
                    if names
                        .get("@source-language")
                        .is_some_and(|language| matches!(
                            language.as_str(),
                            "typescript" | "javascript"
                        )) =>
                {
                    return Some(format!(
                        "_universal_div({}, {})",
                        python_expression(left, names)?,
                        python_expression(right, names)?
                    ));
                }
                BinaryOperator::Divide => "/",
                // Python's floor division is native and keeps its exact
                // rounding toward negative infinity.
                BinaryOperator::FloorDivide => "//",
                BinaryOperator::Modulo => "%",
                BinaryOperator::Remainder => {
                    return Some(format!(
                        "_universal_rem({}, {})",
                        python_expression(left, names)?,
                        python_expression(right, names)?
                    ));
                }
                BinaryOperator::Equal => "==",
                BinaryOperator::NotEqual => "!=",
                BinaryOperator::LessThan => "<",
                BinaryOperator::LessThanOrEqual => "<=",
                BinaryOperator::GreaterThan => ">",
                BinaryOperator::GreaterThanOrEqual => ">=",
                BinaryOperator::And => "and",
                BinaryOperator::Or => "or",
            },
            python_expression(right, names)?
        ),
        ExpressionKind::Member { target, member } => {
            format!("{}.{}", python_expression(target, names)?, member)
        }
        ExpressionKind::Unary { operator, operand } => format!(
            "({}{})",
            match operator {
                universal_core::UnaryOperator::Negate => "-",
                universal_core::UnaryOperator::Not => "not ",
            },
            python_expression(operand, names)?
        ),
        ExpressionKind::Index { target, index } => format!(
            "{}[{}]",
            python_expression(target, names)?,
            python_expression(index, names)?
        ),
        ExpressionKind::Length { value, float } => {
            let length = format!("len({})", python_expression(value, names)?);
            if *float {
                format!("float({length})")
            } else {
                length
            }
        }
        ExpressionKind::Await { value } => {
            format!("(await {})", python_expression(value, names)?)
        }
        ExpressionKind::Array { elements } => format!(
            "[{}]",
            elements
                .iter()
                .map(|element| python_expression(element, names))
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        ),
        ExpressionKind::Object { entries } => format!(
            "{{{}}}",
            entries
                .iter()
                .map(|entry| Some(format!(
                    "{}: {}",
                    serde_json::to_string(&entry.key).ok()?,
                    python_expression(&entry.value, names)?
                )))
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        ),
        // Python dicts and sets preserve insertion order, matching the IR order.
        ExpressionKind::Map { entries } => format!(
            "{{{}}}",
            entries
                .iter()
                .map(|entry| Some(format!(
                    "{}: {}",
                    python_expression(&entry.key, names)?,
                    python_expression(&entry.value, names)?
                )))
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        ),
        ExpressionKind::Set { elements } => {
            if elements.is_empty() {
                // `{}` is an empty dict in Python; only `set()` is an empty set.
                "set()".to_string()
            } else {
                format!(
                    "{{{}}}",
                    elements
                        .iter()
                        .map(|element| python_expression(element, names))
                        .collect::<Option<Vec<_>>>()?
                        .join(", ")
                )
            }
        }
        // Python `in` checks map keys for a dict and elements for a set, which
        // is exactly JavaScript `Map.has`/`Set.has`.
        ExpressionKind::Contains {
            collection, value, ..
        } => format!(
            "({} in {})",
            python_expression(value, names)?,
            python_expression(collection, names)?
        ),
        // Python `dict.get` yields `None` for a missing key, which is
        // exactly the absent-key semantics `MapGet` models.
        ExpressionKind::MapGet { collection, key } => format!(
            "({}.get({}))",
            python_expression(collection, names)?,
            python_expression(key, names)?
        ),
        ExpressionKind::SetInsert { collection, value } => format!(
            "({}.add({}))",
            python_expression(collection, names)?,
            python_expression(value, names)?
        ),
        // `discard`/`pop(.., None)` return `None`/the value, so membership
        // is tested first (short-circuit) to reproduce the boolean result:
        // absent member -> `False` without touching the collection.
        ExpressionKind::CollectionDelete {
            collection,
            value,
            set,
        } => {
            let collection = python_expression(collection, names)?;
            let value = python_expression(value, names)?;
            if *set {
                format!("({value} in {collection} and not {collection}.discard({value}))")
            } else {
                format!("({value} in {collection} and not {collection}.pop({value}, None) is None)")
            }
        }
        ExpressionKind::CollectionClear { collection } => {
            format!("({}.clear())", python_expression(collection, names)?)
        }
        ExpressionKind::New { callee, arguments } => {
            // `__some` is the Rust frontend's marker for an `Option` value: the
            // IR `New` node carries the payload without inventing a type, and
            // Python represents it by the payload itself (or None for absent).
            if let ExpressionKind::Identifier { declaration_id } = &callee.kind {
                if declaration_id == "__some" {
                    let [argument] = arguments.as_slice() else {
                        return None;
                    };
                    return python_expression(argument, names);
                }
            }
            format!(
                "{}({})",
                python_expression(callee, names)?,
                arguments
                    .iter()
                    .map(|argument| python_expression(argument, names))
                    .collect::<Option<Vec<_>>>()?
                    .join(", ")
            )
        }
        ExpressionKind::Conditional {
            condition,
            then_value,
            else_value,
        } => format!(
            "({} if {} else {})",
            python_expression(then_value, names)?,
            python_expression(condition, names)?,
            python_expression(else_value, names)?
        ),
        ExpressionKind::Lambda { parameters, body } => format!(
            "lambda {}: {}",
            parameters
                .iter()
                .map(|parameter| parameter.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            python_expression(body, names)?
        ),
    })
}

fn rust_float_literal(value: &str) -> String {
    if value.contains(['.', 'e', 'E']) {
        value.to_string()
    } else {
        format!("{value}.0")
    }
}

/// Rust types whose assignment copies instead of moving.
/// Field types that are `Copy` in generated Rust (numbers, booleans, unit, enums).
/// Reading anything else out of `&self` must clone. Enum markers are inserted before
/// classes are visited only when enums precede them, so unknown names count as non-Copy,
/// which is always safe (an extra clone).
fn is_rust_copy_field(ty: &TypeRef, names: &BTreeMap<String, String>) -> bool {
    match &ty.kind {
        TypeRefKind::Primitive(PrimitiveType::Integer)
        | TypeRefKind::Primitive(PrimitiveType::Float)
        | TypeRefKind::Primitive(PrimitiveType::Boolean)
        | TypeRefKind::Primitive(PrimitiveType::Unit) => true,
        TypeRefKind::Named(id) => names.contains_key(&format!("{id}#enum")),
        _ => false,
    }
}

/// Renders an expression whose value is moved out (returned, bound, assigned). A field
/// read through `self` of a non-`Copy` type is cloned, since `&self` cannot give it up.
fn rust_value_expression(
    expression: &Expression,
    names: &BTreeMap<String, String>,
) -> Option<String> {
    let rendered = rust_expression(expression, names)?;
    if let ExpressionKind::Member { target, member } = &expression.kind {
        if let ExpressionKind::Identifier { declaration_id } = &target.kind {
            if names.get(declaration_id).is_some_and(|name| name == "self")
                && names.contains_key(&format!("#noncopy:{member}"))
            {
                return Some(format!("{rendered}.clone()"));
            }
        }
    }
    Some(rendered)
}

fn is_rust_copy_type(ty: &TypeRef) -> bool {
    match &ty.kind {
        TypeRefKind::Primitive(_) => true,
        TypeRefKind::Optional(inner) => is_rust_copy_type(inner),
        _ => false,
    }
}

fn literal_is_zero(expression: &Expression) -> bool {
    match &expression.kind {
        ExpressionKind::Literal {
            value: LiteralValue::Integer(value) | LiteralValue::Float(value),
        } => value.parse::<f64>().is_ok_and(|number| number == 0.0),
        _ => false,
    }
}

/// Rust conditions must be `bool`. Python and JavaScript accept numbers,
/// strings, collections and `None`, whose truthiness differs between the two
/// languages, so only syntactically boolean expressions are accepted until
/// types are tracked.
/// Conditions that are already boolean in the source. `and`/`or` return an
/// operand in the source languages, so they only equal Rust's `&&`/`||` when
/// both operands are boolean here.
fn rust_boolean_condition(
    expression: &Expression,
    names: &BTreeMap<String, String>,
) -> Option<String> {
    match &expression.kind {
        ExpressionKind::Literal {
            value: LiteralValue::Boolean(_),
        }
        | ExpressionKind::Binary {
            operator:
                BinaryOperator::Equal
                | BinaryOperator::NotEqual
                | BinaryOperator::LessThan
                | BinaryOperator::LessThanOrEqual
                | BinaryOperator::GreaterThan
                | BinaryOperator::GreaterThanOrEqual,
            ..
        } => rust_expression(expression, names),
        ExpressionKind::Unary {
            operator: universal_core::UnaryOperator::Not,
            operand,
        } => Some(format!("!({})", rust_condition(operand, names)?)),
        ExpressionKind::Binary {
            operator: operator @ (BinaryOperator::And | BinaryOperator::Or),
            left,
            right,
        } => Some(format!(
            "({} {} {})",
            rust_boolean_condition(left, names)?,
            if matches!(operator, BinaryOperator::And) {
                "&&"
            } else {
                "||"
            },
            rust_boolean_condition(right, names)?
        )),
        ExpressionKind::Identifier { declaration_id }
            if names.contains_key(&boolean_marker(declaration_id)) =>
        {
            names.get(declaration_id).cloned()
        }
        // Map/set membership renders as a Rust `bool` expression.
        ExpressionKind::Contains { .. } => rust_expression(expression, names),
        _ => None,
    }
}

/// Rust `if`/`while`/`!` need a `bool`. Source truthiness is reproduced only
/// where the languages agree: numbers are truthy exactly when non-zero and
/// strings exactly when non-empty. Collections and optionals differ and stay
/// refused.
fn rust_condition(expression: &Expression, names: &BTreeMap<String, String>) -> Option<String> {
    if let Some(condition) = rust_boolean_condition(expression, names) {
        return Some(condition);
    }
    let marker = |id: &str, kind: &str| names.contains_key(&format!("{kind}:{id}"));
    match &expression.kind {
        ExpressionKind::Literal {
            value: LiteralValue::Integer(value),
        } => Some(format!("({value} != 0)")),
        ExpressionKind::Literal {
            value: LiteralValue::Float(value),
        } => Some(format!("({value} != 0.0)")),
        ExpressionKind::Literal {
            value: LiteralValue::String(value),
        } => Some(format!(
            "(!{}.is_empty())",
            serde_json::to_string(value).ok()?
        )),
        ExpressionKind::Identifier { declaration_id } if marker(declaration_id, "@int") => {
            Some(format!("({} != 0)", names.get(declaration_id)?))
        }
        ExpressionKind::Identifier { declaration_id } if marker(declaration_id, "@float") => {
            Some(format!("({} != 0.0)", names.get(declaration_id)?))
        }
        ExpressionKind::Identifier { declaration_id } if marker(declaration_id, "@str") => {
            Some(format!("(!{}.is_empty())", names.get(declaration_id)?))
        }
        ExpressionKind::Call { callee, .. } => match &callee.kind {
            ExpressionKind::Identifier { declaration_id } if marker(declaration_id, "@int") => {
                Some(format!("({}() != 0)", names.get(declaration_id)?))
            }
            ExpressionKind::Identifier { declaration_id } if marker(declaration_id, "@float") => {
                Some(format!("({}() != 0.0)", names.get(declaration_id)?))
            }
            ExpressionKind::Identifier { declaration_id } if marker(declaration_id, "@str") => {
                Some(format!("(!{}().is_empty())", names.get(declaration_id)?))
            }
            _ => None,
        },
        ExpressionKind::Length { float, .. } => {
            let rendered = rust_expression(expression, names)?;
            Some(format!(
                "({rendered} != {})",
                if *float { "0.0" } else { "0" }
            ))
        }
        _ => None,
    }
}

fn is_string_expression(expression: &Expression, names: &BTreeMap<String, String>) -> bool {
    match &expression.kind {
        ExpressionKind::Literal {
            value: LiteralValue::String(_),
        } => true,
        ExpressionKind::Identifier { declaration_id } => {
            names.contains_key(&format!("@str:{declaration_id}"))
        }
        ExpressionKind::Call { callee, .. } => match &callee.kind {
            ExpressionKind::Identifier { declaration_id } => {
                names.contains_key(&format!("@str:{declaration_id}"))
            }
            _ => false,
        },
        ExpressionKind::Member { member, .. } => names.contains_key(&format!("#strfield:{member}")),
        ExpressionKind::Binary {
            operator: BinaryOperator::Add,
            left,
            right,
        } => is_string_expression(left, names) || is_string_expression(right, names),
        _ => false,
    }
}

/// A call argument is moved into the callee. Strings are immutable in the source
/// languages and often reused afterwards, so pass a clone of a string variable.
fn rust_argument(expression: &Expression, names: &BTreeMap<String, String>) -> Option<String> {
    if let ExpressionKind::Identifier { declaration_id } = &expression.kind {
        if names.contains_key(&format!("@str:{declaration_id}")) {
            return Some(format!("{}.clone()", names.get(declaration_id)?));
        }
    }
    rust_value_expression(expression, names)
}

/// Renders an already-optional value without unwrapping it. Used only for an
/// optional function return, where the IR value itself has type `Option<T>`.
fn rust_optional_expression(
    expression: &Expression,
    names: &BTreeMap<String, String>,
) -> Option<String> {
    if let ExpressionKind::Identifier { declaration_id } = &expression.kind {
        if names.contains_key(&format!("@opt:{declaration_id}")) {
            return Some(format!("{}.clone()", names.get(declaration_id)?));
        }
        return None;
    }
    rust_expression(expression, names)
}

fn rust_expression(expression: &Expression, names: &BTreeMap<String, String>) -> Option<String> {
    Some(match &expression.kind {
        ExpressionKind::Literal { value } => match value {
            LiteralValue::Unit => "()".to_string(),
            LiteralValue::Boolean(value) => value.to_string(),
            LiteralValue::Integer(value) => {
                // Rust integers are fixed-width; an out-of-range literal would
                // not compile and cannot preserve Python's arbitrary precision.
                if value
                    .parse::<i128>()
                    .map_or(true, |number| number > i64::MAX as i128)
                {
                    return None;
                }
                value.clone()
            }
            LiteralValue::Float(value) => rust_float_literal(value),
            LiteralValue::String(value) => {
                format!("String::from({})", serde_json::to_string(value).ok()?)
            }
        },
        // Reading an optional outside a null comparison assumes the source narrowed it
        // (`if (x === null) return ...;`); a `None` here panics instead of silently
        // computing with `null`. Direct optional returns use
        // `rust_optional_expression`, which preserves the bare `Option`.
        ExpressionKind::Identifier { declaration_id }
            if names.contains_key(&format!("@opt:{declaration_id}")) =>
        {
            format!("{}.clone().unwrap()", names.get(declaration_id)?)
        }
        ExpressionKind::Identifier { declaration_id } => names.get(declaration_id)?.clone(),
        ExpressionKind::Call { callee, arguments } => format!(
            "{}({})",
            rust_expression(callee, names)?,
            arguments
                .iter()
                .map(|argument| rust_argument(argument, names))
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        ),
        ExpressionKind::Binary {
            operator,
            left,
            right,
        } => {
            // Rust's `&&`/`||` are boolean-only, while Python and TypeScript
            // return an operand. Without element types, refuse rather than emit
            // code that cannot compile for non-boolean operands.
            if matches!(operator, BinaryOperator::And | BinaryOperator::Or) {
                return rust_condition(expression, names);
            }
            // Python raises on division or modulo by zero; Rust float division
            // and modulo return infinity/NaN. A literal zero divisor is unsafe.
            // (`Remainder` is excluded: JavaScript/Go produce NaN for floats and
            // the targets do the same.)
            if matches!(operator, BinaryOperator::Divide | BinaryOperator::Modulo)
                && literal_is_zero(right)
            {
                return None;
            }
            // `Option<T> == None` is not `Option<T> == ()` in Rust.
            let unit_on_right = matches!(
                right.kind,
                ExpressionKind::Literal {
                    value: LiteralValue::Unit
                }
            );
            let unit_on_left = matches!(
                left.kind,
                ExpressionKind::Literal {
                    value: LiteralValue::Unit
                }
            );
            if matches!(operator, BinaryOperator::Equal | BinaryOperator::NotEqual)
                && unit_on_right != unit_on_left
            {
                let operand = if unit_on_right { left } else { right };
                let rendered = match &operand.kind {
                    ExpressionKind::Identifier { declaration_id }
                        if names.contains_key(&format!("@opt:{declaration_id}")) =>
                    {
                        names.get(declaration_id)?.clone()
                    }
                    _ => rust_expression(operand, names)?,
                };
                return Some(if matches!(operator, BinaryOperator::Equal) {
                    format!("({rendered}).is_none()")
                } else {
                    format!("({rendered}).is_some()")
                });
            }
            let left_is_string = is_string_expression(left, names);
            let right_is_string = is_string_expression(right, names);
            // Python `str * int` repeats the string; no target IR operator
            // represents repetition, and Rust's numeric adapter rejects strings.
            if matches!(operator, BinaryOperator::Multiply) && (left_is_string || right_is_string) {
                return None;
            }
            let both_integers =
                is_integer_expression(left, names) && is_integer_expression(right, names);
            let left = rust_expression(left, names)?;
            let right = rust_expression(right, names)?;
            match operator {
                // Python's `str + str` has no direct Rust `+` for two owned
                // strings; when one side is a string literal, format! preserves it.
                BinaryOperator::Add if left_is_string || right_is_string => {
                    format!("format!(\"{{}}{{}}\", {left}, {right})")
                }
                // Python `/` always produces a float, including for integers.
                // Integer operands get Python's zero-division check; Rust float
                // division would silently return infinity instead.
                BinaryOperator::Divide if both_integers => {
                    format!("numeric::div_int({left}, {right})")
                }
                BinaryOperator::Divide => {
                    // Python raises ZeroDivisionError for a zero float divisor;
                    // Rust returns infinity. TypeScript/Go float division returns
                    // infinity in those languages too, so only Python gets the check.
                    if names
                        .get("@source-language")
                        .is_some_and(|language| language == "python")
                    {
                        format!("numeric::div_float(({left}) as f64, ({right}) as f64)")
                    } else {
                        format!("(({left}) as f64 / ({right}) as f64)")
                    }
                }
                // Python's `%` floors (the result follows the divisor's sign),
                // while Rust's `%` truncates; JavaScript/Go `%` truncate. The
                // numeric adapter reproduces each exact behavior.
                // Python `//` rounds toward negative infinity for both integer
                // and float operands and raises on a zero divisor.
                BinaryOperator::FloorDivide => format!("numeric::div_floor({left}, {right})"),
                BinaryOperator::Modulo => format!("numeric::rem({left}, {right})"),
                BinaryOperator::Remainder => format!("numeric::rem_trunc({left}, {right})"),
                // Python integers are unbounded; fixed-width Rust integers would wrap
                // (release) or panic (debug). Route arithmetic through the generated
                // `numeric` module, which fails deterministically on integer overflow.
                BinaryOperator::Add => format!("numeric::add({left}, {right})"),
                BinaryOperator::Subtract => format!("numeric::sub({left}, {right})"),
                BinaryOperator::Multiply => format!("numeric::mul({left}, {right})"),
                other => format!(
                    "({left} {} {right})",
                    match other {
                        BinaryOperator::Add => "+",
                        BinaryOperator::Subtract => "-",
                        BinaryOperator::Multiply => "*",
                        BinaryOperator::Equal => "==",
                        BinaryOperator::NotEqual => "!=",
                        BinaryOperator::LessThan => "<",
                        BinaryOperator::LessThanOrEqual => "<=",
                        BinaryOperator::GreaterThan => ">",
                        BinaryOperator::GreaterThanOrEqual => ">=",
                        BinaryOperator::And => "&&",
                        BinaryOperator::Or => "||",
                        BinaryOperator::Modulo | BinaryOperator::Remainder => {
                            unreachable!("handled above")
                        }
                        BinaryOperator::Divide | BinaryOperator::FloorDivide => {
                            unreachable!("handled above")
                        }
                    }
                ),
            }
        }
        ExpressionKind::Member { target, member } => {
            let separator = match &target.kind {
                ExpressionKind::Identifier { declaration_id }
                    if names.contains_key(&format!("{declaration_id}#enum")) =>
                {
                    "::"
                }
                _ => ".",
            };
            format!("{}{separator}{}", rust_expression(target, names)?, member)
        }
        ExpressionKind::Unary { operator, operand } => match operator {
            // Rust has no `!` on numbers; JavaScript/Python truthiness negation
            // is only representable when the operand is provably boolean.
            universal_core::UnaryOperator::Not => {
                format!("!({})", rust_condition(operand, names)?)
            }
            universal_core::UnaryOperator::Negate => {
                format!("(-{})", rust_expression(operand, names)?)
            }
        },
        // Reads of `Vec` elements: the index is converted through `i64` and `usize::try_from`
        // so a negative index panics (Python would wrap, JavaScript would yield undefined).
        // `String` indexing has no faithful Rust equivalent and element types are not
        // tracked, so only non-string targets are accepted and the element is cloned.
        ExpressionKind::Index { target, index } => {
            if is_negative_index(index) {
                return None;
            }
            // Python indexes a string by code point; Rust's `chars().nth` is
            // the same unit (JavaScript's UTF-16 indexing is a documented
            // restriction of this row). An out-of-range index panics, as
            // Python raises IndexError.
            if is_string_expression(target, names) {
                return Some(format!(
                    "{}.chars().nth(usize::try_from(({}) as i64).expect(\"negative index\")).expect(\"string index out of bounds\").to_string()",
                    rust_expression(target, names)?,
                    rust_expression(index, names)?
                ));
            }
            if let ExpressionKind::Identifier { declaration_id } = &target.kind {
                if names.contains_key(&format!("@set:{declaration_id}")) {
                    return None;
                }
                if names.contains_key(&format!("@map:{declaration_id}")) {
                    return Some(format!(
                        "{}.get(&{}).cloned().expect(\"missing key\")",
                        names.get(declaration_id)?,
                        rust_expression(index, names)?
                    ));
                }
            }
            format!(
                "{}[usize::try_from(({}) as i64).expect(\"negative index\")].clone()",
                rust_expression(target, names)?,
                rust_expression(index, names)?
            )
        }
        ExpressionKind::Length { value, float } => format!(
            "({}.len() as {})",
            rust_expression(value, names)?,
            if *float { "f64" } else { "i64" }
        ),
        ExpressionKind::Await { value } => {
            format!("{}.await", rust_expression(value, names)?)
        }
        ExpressionKind::Array { elements } => format!(
            "vec![{}]",
            elements
                .iter()
                .map(|element| rust_expression(element, names))
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        ),
        ExpressionKind::New { callee, arguments } => {
            // `__some` is the Rust frontend's marker for an `Option` value.
            if let ExpressionKind::Identifier { declaration_id } = &callee.kind {
                if declaration_id == "__some" {
                    let [argument] = arguments.as_slice() else {
                        return None;
                    };
                    return Some(format!("Some({})", rust_argument(argument, names)?));
                }
            }
            format!(
                "{}::new({})",
                rust_expression(callee, names)?,
                arguments
                    .iter()
                    .map(|argument| rust_argument(argument, names))
                    .collect::<Option<Vec<_>>>()?
                    .join(", ")
            )
        }
        ExpressionKind::Conditional {
            condition,
            then_value,
            else_value,
        } => format!(
            "if {} {{ {} }} else {{ {} }}",
            rust_expression(condition, names)?,
            rust_expression(then_value, names)?,
            rust_expression(else_value, names)?
        ),
        ExpressionKind::Lambda { parameters, body } => format!(
            "|{}| {}",
            parameters
                .iter()
                .map(|parameter| parameter.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            rust_expression(body, names)?
        ),
        // Object/map/set literals are insertion-ordered in the source; Rust's
        // HashMap, BTreeMap and HashSet all reorder, so there is no faithful std
        // representation and these are refused rather than reordered silently.
        // An empty collection has no order to lose, so it is safe to construct;
        // entries would make iteration order observable and stay refused.
        ExpressionKind::Map { entries } if entries.is_empty() => {
            "std::collections::HashMap::new()".to_string()
        }
        ExpressionKind::Set { elements } if elements.is_empty() => {
            "std::collections::HashSet::new()".to_string()
        }
        ExpressionKind::Object { .. } | ExpressionKind::Map { .. } | ExpressionKind::Set { .. } => {
            return None
        }
        ExpressionKind::Contains {
            collection,
            value,
            set,
        } => {
            let collection = rust_expression(collection, names)?;
            let value = rust_expression(value, names)?;
            // A map is queried by key and a set by value; both borrow the
            // collection, so it stays usable afterwards.
            if *set {
                format!("({collection}).contains(&({value}))")
            } else {
                format!("({collection}).contains_key(&({value}))")
            }
        }
        // `HashMap::get` yields `Option`; cloning keeps the owned-value
        // convention of the other Rust collection reads.
        ExpressionKind::MapGet { collection, key } => {
            let collection = rust_expression(collection, names)?;
            let key = rust_expression(key, names)?;
            format!("({collection}).get(&({key})).cloned()")
        }
        // Only locally created sets render (see `collected_local_collection_ids`).
        ExpressionKind::SetInsert { collection, value } => {
            let ExpressionKind::Identifier { declaration_id } = &collection.kind else {
                return None;
            };
            if !names.contains_key(&format!("@localset:{declaration_id}")) {
                return None;
            }
            let collection = rust_expression(collection, names)?;
            let value = rust_expression(value, names)?;
            format!("({collection}).insert({value})")
        }
        // Only locally created collections render (same rule as inserts).
        ExpressionKind::CollectionDelete {
            collection,
            value,
            set,
        } => {
            let ExpressionKind::Identifier { declaration_id } = &collection.kind else {
                return None;
            };
            let marker = if *set {
                format!("@localset:{declaration_id}")
            } else {
                format!("@localmap:{declaration_id}")
            };
            if !names.contains_key(&marker) {
                return None;
            }
            let collection = rust_expression(collection, names)?;
            let value = rust_expression(value, names)?;
            if *set {
                format!("({collection}).remove(&({value}))")
            } else {
                format!("({collection}).remove(&({value})).is_some()")
            }
        }
        // Only locally created collections render (same rule as inserts).
        ExpressionKind::CollectionClear { collection } => {
            let ExpressionKind::Identifier { declaration_id } = &collection.kind else {
                return None;
            };
            if !names.contains_key(&format!("@localmap:{declaration_id}"))
                && !names.contains_key(&format!("@localset:{declaration_id}"))
            {
                return None;
            }
            let collection = rust_expression(collection, names)?;
            format!("({collection}).clear()")
        }
    })
}

/// Object literals in a `return` are only representable when the declared
/// return type is a map (Python dict); a class-typed return would emit a dict
/// where the class is expected.
fn python_object_return_is_unsupported(statement: &Statement, return_ty: &TypeRef) -> bool {
    if matches!(return_ty.kind, TypeRefKind::Map { .. }) {
        return false;
    }
    fn walk(statement: &Statement) -> bool {
        match &statement.kind {
            StatementKind::Return { value: Some(value) } => {
                matches!(value.kind, ExpressionKind::Object { .. })
            }
            StatementKind::Block { statements } => statements.iter().any(walk),
            StatementKind::If {
                then_branch,
                else_branch,
                ..
            } => walk(then_branch) || else_branch.as_ref().is_some_and(|branch| walk(branch)),
            StatementKind::While { body, .. } | StatementKind::ForEach { body, .. } => walk(body),
            StatementKind::For {
                initializer, body, ..
            } => {
                initializer
                    .as_ref()
                    .is_some_and(|initializer| walk(initializer))
                    || walk(body)
            }
            StatementKind::Switch { cases, .. } => {
                cases.iter().any(|case| case.statements.iter().any(walk))
            }
            StatementKind::Try {
                body,
                catch,
                finally,
            } => {
                walk(body)
                    || catch.as_ref().is_some_and(|catch| walk(&catch.body))
                    || finally.as_ref().is_some_and(|finally| walk(finally))
            }
            _ => false,
        }
    }
    walk(statement)
}

fn python_block(
    statement: &Statement,
    indent: usize,
    lines: &mut Vec<String>,
    names: &BTreeMap<String, String>,
) -> Option<()> {
    fn push_lines(
        statement: &Statement,
        indent: usize,
        lines: &mut Vec<String>,
        names: &BTreeMap<String, String>,
    ) -> Option<()> {
        let prefix = "    ".repeat(indent);
        match &statement.kind {
            StatementKind::Block { statements } => {
                for statement in statements {
                    push_lines(statement, indent, lines, names)?;
                }
            }
            StatementKind::Let {
                binding,
                initializer,
            } => {
                let ty = python_type(binding.ty.as_ref()?, names)?;
                // An object literal is only a target value when the declared
                // type is a map (Python dict). For a class-typed binding the
                // literal would become a dict where the class is expected.
                if initializer.as_ref().is_some_and(|initializer| {
                    matches!(initializer.kind, ExpressionKind::Object { .. })
                        && !matches!(
                            binding.ty.as_ref().map(|ty| &ty.kind),
                            Some(TypeRefKind::Map { .. })
                        )
                }) {
                    return None;
                }
                match initializer {
                    Some(initializer) => lines.push(format!(
                        "{prefix}{}: {} = {}",
                        binding.name,
                        ty,
                        python_expression(initializer, names)?
                    )),
                    None => lines.push(format!("{prefix}{}: {ty}", binding.name)),
                }
            }
            StatementKind::Expression { expression } => {
                lines.push(format!("{prefix}{}", python_expression(expression, names)?))
            }
            StatementKind::Return { value } => match value {
                Some(value) => lines.push(format!(
                    "{prefix}return {}",
                    python_expression(value, names)?
                )),
                None => lines.push(format!("{prefix}return")),
            },
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                lines.push(format!(
                    "{prefix}if {}:",
                    python_expression(condition, names)?
                ));
                push_lines(then_branch, indent + 1, lines, names)?;
                if let Some(branch) = else_branch {
                    lines.push(format!("{prefix}else:"));
                    push_lines(branch, indent + 1, lines, names)?;
                }
            }
            StatementKind::While { condition, body } => {
                lines.push(format!(
                    "{prefix}while {}:",
                    python_expression(condition, names)?
                ));
                push_lines(body, indent + 1, lines, names)?;
            }
            StatementKind::Assignment { target, value } => lines.push(format!(
                "{prefix}{} = {}",
                python_expression(target, names)?,
                python_expression(value, names)?
            )),
            StatementKind::For {
                initializer,
                condition,
                update,
                body,
            } => {
                if let Some(initializer) = initializer {
                    push_lines(initializer, indent, lines, names)?;
                }
                let condition = match condition
                    .as_ref()
                    .map(|condition| python_expression(condition, names))
                {
                    Some(Some(condition)) => condition,
                    Some(None) => return None,
                    None => "True".to_string(),
                };
                lines.push(format!("{prefix}while {condition}:"));
                push_lines(body, indent + 1, lines, names)?;
                if let Some(update) = update {
                    lines.push(format!(
                        "{}{}",
                        "    ".repeat(indent + 1),
                        python_expression(update, names)?
                    ));
                }
            }
            StatementKind::ForEach {
                binding,
                iterable,
                body,
            } => {
                lines.push(format!(
                    "{prefix}for {} in {}:",
                    binding.name,
                    python_expression(iterable, names)?
                ));
                push_lines(body, indent + 1, lines, names)?;
            }
            StatementKind::Break => lines.push(format!("{prefix}break")),
            StatementKind::Continue => lines.push(format!("{prefix}continue")),
            // Source `throw` accepts any value; Python can only raise exceptions.
            StatementKind::Throw { value } => lines.push(format!(
                "{prefix}raise _UniversalThrown({})",
                python_expression(value, names)?
            )),
            StatementKind::Try {
                body,
                catch,
                finally,
            } => {
                lines.push(format!("{prefix}try:"));
                push_lines(body, indent + 1, lines, names)?;
                if let Some(catch) = catch {
                    // Only source-level throws are catchable (matches the Go backend);
                    // duck-typed so a throw from another module is still recognized.
                    lines.push(format!("{prefix}except Exception as _universal_caught:"));
                    lines.push(format!(
                        "{prefix}    if not hasattr(_universal_caught, \"universal_value\"):"
                    ));
                    lines.push(format!("{prefix}        raise"));
                    if let Some(binding) = &catch.binding {
                        lines.push(format!(
                            "{prefix}    {} = _universal_caught.universal_value",
                            binding.name
                        ));
                    }
                    push_lines(&catch.body, indent + 1, lines, names)?;
                }
                if let Some(finally) = finally {
                    lines.push(format!("{prefix}finally:"));
                    push_lines(finally, indent + 1, lines, names)?;
                }
            }
            StatementKind::Switch {
                discriminant,
                cases,
            } => {
                if !matches!(
                    discriminant.kind,
                    ExpressionKind::Identifier { .. } | ExpressionKind::Literal { .. }
                ) {
                    return None;
                }
                let discriminant = python_expression(discriminant, names)?;
                let mut first = true;
                // Empty cases group with the next non-empty one (`case 1: case 2: body`).
                let mut pending: Vec<String> = Vec::new();
                for (index, case) in cases.iter().enumerate() {
                    let is_default = case.test.is_none();
                    if is_default && index + 1 != cases.len() {
                        return None;
                    }
                    if let Some(test) = &case.test {
                        pending.push(format!(
                            "{} == {}",
                            discriminant,
                            python_expression(test, names)?
                        ));
                        if case.statements.is_empty() {
                            continue;
                        }
                    }
                    let last = case.statements.last().map(|statement| &statement.kind);
                    let ends_with_break = matches!(last, Some(StatementKind::Break));
                    let ends_with_return = matches!(last, Some(StatementKind::Return { .. }));
                    if !is_default && !ends_with_break && !ends_with_return {
                        return None;
                    }
                    if is_default {
                        // A default reached through grouped labels is still `else`.
                        lines.push(format!("{prefix}else:"));
                    } else {
                        let condition = std::mem::take(&mut pending).join(" or ");
                        lines.push(format!(
                            "{prefix}{} {condition}:",
                            if first { "if" } else { "elif" }
                        ));
                    }
                    pending.clear();
                    first = false;
                    let count = if ends_with_break {
                        case.statements.len() - 1
                    } else {
                        case.statements.len()
                    };
                    for statement in &case.statements[..count] {
                        push_lines(statement, indent + 1, lines, names)?;
                    }
                }
            }
        }
        Some(())
    }
    push_lines(statement, indent, lines, names)?;
    Some(())
}

fn collected_assigned_ids(
    statement: &Statement,
    assigned: &mut std::collections::BTreeSet<String>,
) {
    match &statement.kind {
        StatementKind::Block { statements } => {
            for statement in statements {
                collected_assigned_ids(statement, assigned);
            }
        }
        StatementKind::Assignment { target, .. } => {
            if let ExpressionKind::Identifier { declaration_id } = &target.kind {
                assigned.insert(declaration_id.clone());
            }
        }
        StatementKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            collected_assigned_ids(then_branch, assigned);
            if let Some(branch) = else_branch {
                collected_assigned_ids(branch, assigned);
            }
        }
        StatementKind::While { body, .. } => collected_assigned_ids(body, assigned),
        StatementKind::For {
            initializer, body, ..
        } => {
            if let Some(initializer) = initializer {
                collected_assigned_ids(initializer, assigned);
            }
            collected_assigned_ids(body, assigned);
        }
        StatementKind::ForEach { body, .. } => collected_assigned_ids(body, assigned),
        StatementKind::Throw { .. } => {}
        StatementKind::Try {
            body,
            catch,
            finally,
        } => {
            collected_assigned_ids(body, assigned);
            if let Some(catch) = catch {
                collected_assigned_ids(&catch.body, assigned);
            }
            if let Some(finally) = finally {
                collected_assigned_ids(finally, assigned);
            }
        }
        StatementKind::Switch { cases, .. } => {
            for case in cases {
                for statement in &case.statements {
                    collected_assigned_ids(statement, assigned);
                }
            }
        }
        StatementKind::Let { .. }
        | StatementKind::Expression { .. }
        | StatementKind::Return { .. }
        | StatementKind::Break
        | StatementKind::Continue => {}
    }
}

/// IDs of locally declared `Map`/`Set` bindings. Rust receives collections
/// by value, so mutating a *parameter* collection would not reach the
/// caller (the same reason index assignment to `Vec` parameters is
/// refused); a locally created collection mutated and read within the same
/// function is sound and renders as `insert` calls.
fn collected_local_collection_ids(
    statement: &Statement,
    maps: &mut std::collections::BTreeSet<String>,
    sets: &mut std::collections::BTreeSet<String>,
) {
    match &statement.kind {
        StatementKind::Block { statements } => {
            for statement in statements {
                collected_local_collection_ids(statement, maps, sets);
            }
        }
        StatementKind::Let { binding, .. } => {
            if let Some(ty) = binding.ty.as_ref() {
                match &ty.kind {
                    TypeRefKind::Map { .. } => {
                        maps.insert(binding.id.clone());
                    }
                    TypeRefKind::Set(_) => {
                        sets.insert(binding.id.clone());
                    }
                    _ => {}
                }
            }
        }
        StatementKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            collected_local_collection_ids(then_branch, maps, sets);
            if let Some(branch) = else_branch {
                collected_local_collection_ids(branch, maps, sets);
            }
        }
        StatementKind::While { body, .. } => collected_local_collection_ids(body, maps, sets),
        StatementKind::For {
            initializer, body, ..
        } => {
            if let Some(initializer) = initializer {
                collected_local_collection_ids(initializer, maps, sets);
            }
            collected_local_collection_ids(body, maps, sets);
        }
        StatementKind::ForEach { body, .. } => collected_local_collection_ids(body, maps, sets),
        StatementKind::Try {
            body,
            catch,
            finally,
        } => {
            collected_local_collection_ids(body, maps, sets);
            if let Some(catch) = catch {
                collected_local_collection_ids(&catch.body, maps, sets);
            }
            if let Some(finally) = finally {
                collected_local_collection_ids(finally, maps, sets);
            }
        }
        StatementKind::Switch { cases, .. } => {
            for case in cases {
                for statement in &case.statements {
                    collected_local_collection_ids(statement, maps, sets);
                }
            }
        }
        _ => {}
    }
}

fn rust_block(
    statement: &Statement,
    indent: usize,
    lines: &mut Vec<String>,
    names: &BTreeMap<String, String>,
    assigned: &std::collections::BTreeSet<String>,
    return_ty: Option<&TypeRef>,
) -> Option<()> {
    fn push_lines(
        statement: &Statement,
        indent: usize,
        lines: &mut Vec<String>,
        names: &BTreeMap<String, String>,
        assigned: &std::collections::BTreeSet<String>,
        return_ty: Option<&TypeRef>,
    ) -> Option<()> {
        let prefix = "    ".repeat(indent);
        match &statement.kind {
            StatementKind::Block { statements } => {
                for statement in statements {
                    push_lines(statement, indent, lines, names, assigned, return_ty)?;
                }
            }
            StatementKind::Let {
                binding,
                initializer,
            } => {
                let binding_ty = binding.ty.as_ref()?;
                let ty = rust_type(binding_ty, names)?;
                // Python/TypeScript assignment aliases heap values; Rust moves
                // non-Copy values. Refuse rather than change observable aliasing.
                if initializer.as_ref().is_some_and(|initializer| {
                    matches!(initializer.kind, ExpressionKind::Identifier { .. })
                        && !is_rust_copy_type(binding_ty)
                }) {
                    return None;
                }
                // Class instances may receive `&mut self` method calls; the extra `mut`
                // is harmless (an `unused_mut` warning at worst). Otherwise `mut` is
                // required only when the source allows reassignment *and* the body
                // reassigns; a `const` binding is never made mutable here.
                let mutability = if (binding.mutable && assigned.contains(&binding.id))
                    || names.contains_key(&format!("@localmap:{}", binding.id))
                    || names.contains_key(&format!("@localset:{}", binding.id))
                    || matches!(binding_ty.kind, universal_core::TypeRefKind::Named(_))
                    || matches!(&binding_ty.kind, universal_core::TypeRefKind::Generic { base, .. }
                        if matches!(base.kind, universal_core::TypeRefKind::Named(_)))
                {
                    "mut "
                } else {
                    ""
                };
                match initializer {
                    Some(initializer) => lines.push(format!(
                        "{prefix}let {mutability}{}: {} = {};",
                        binding.name,
                        ty,
                        rust_value_expression(initializer, names)?
                    )),
                    None => {
                        lines.push(format!("{prefix}let {mutability}{}: {};", binding.name, ty))
                    }
                }
            }
            StatementKind::Expression { expression } => {
                lines.push(format!("{prefix}{};", rust_expression(expression, names)?))
            }
            StatementKind::Return { value } => match value {
                Some(value) => {
                    // An optional return needs the Option variant: `None` for
                    // unit and `Some(..)` for literals. Expressions already
                    // typed `Option<T>` pass through unchanged: identifiers
                    // marked `@opt`, calls returning `Option<T>`, member
                    // accesses, and map lookups (`MapGet` yields an `Option`).
                    // Everything else is refused.
                    let rendered = if return_ty
                        .is_some_and(|ty| matches!(ty.kind, TypeRefKind::Optional(_)))
                    {
                        match &value.kind {
                            ExpressionKind::Literal {
                                value: LiteralValue::Unit,
                            } => "None".to_string(),
                            ExpressionKind::Literal { .. } => {
                                format!("Some({})", rust_expression(value, names)?)
                            }
                            ExpressionKind::Identifier { declaration_id }
                                if names.contains_key(&format!("@opt:{declaration_id}")) =>
                            {
                                rust_optional_expression(value, names)?
                            }
                            ExpressionKind::Call { callee, .. } => {
                                let ExpressionKind::Identifier { declaration_id } = &callee.kind
                                else {
                                    return None;
                                };
                                if *declaration_id == "__some" {
                                    rust_expression(value, names)?
                                } else if names.contains_key(&format!("@opt:{declaration_id}")) {
                                    // The callee already returns `Option<T>`; its
                                    // arguments still use ordinary value rendering.
                                    rust_expression(value, names)?
                                } else {
                                    return None;
                                }
                            }
                            ExpressionKind::Member { .. } | ExpressionKind::MapGet { .. } => {
                                rust_expression(value, names)?
                            }
                            ExpressionKind::New { callee, .. } => {
                                let ExpressionKind::Identifier { declaration_id } = &callee.kind
                                else {
                                    return None;
                                };
                                if *declaration_id == "__some" {
                                    rust_expression(value, names)?
                                } else {
                                    return None;
                                }
                            }
                            _ => return None,
                        }
                    } else {
                        rust_value_expression(value, names)?
                    };
                    lines.push(format!("{prefix}return {rendered};"))
                }
                None => lines.push(format!("{prefix}return;")),
            },
            StatementKind::If {
                condition,
                then_branch,
                else_branch,
            } => {
                lines.push(format!(
                    "{prefix}if {} {{",
                    rust_condition(condition, names)?
                ));
                push_lines(then_branch, indent + 1, lines, names, assigned, return_ty)?;
                lines.push(format!("{prefix}}}"));
                if let Some(branch) = else_branch {
                    lines.push(format!("{prefix}else {{"));
                    push_lines(branch, indent + 1, lines, names, assigned, return_ty)?;
                    lines.push(format!("{prefix}}}"));
                }
            }
            StatementKind::While { condition, body } => {
                lines.push(format!(
                    "{prefix}while {} {{",
                    rust_condition(condition, names)?
                ));
                push_lines(body, indent + 1, lines, names, assigned, return_ty)?;
                lines.push(format!("{prefix}}}"));
            }
            StatementKind::Assignment { target, value } => {
                if let ExpressionKind::Index {
                    target: root,
                    index,
                } = &target.kind
                {
                    // Mutation of a locally created map renders as `insert`;
                    // parameter maps are owned by value here, so mutating
                    // them would not reach the caller and stays refused
                    // (the `Vec` case below is refused for the same reason).
                    let ExpressionKind::Identifier { declaration_id } = &root.kind else {
                        return None;
                    };
                    if !names.contains_key(&format!("@localmap:{declaration_id}")) {
                        return None;
                    }
                    lines.push(format!(
                        "{prefix}let _ = {}.insert({}, {});",
                        rust_expression(root, names)?,
                        rust_expression(index, names)?,
                        rust_value_expression(value, names)?
                    ));
                } else {
                    if let ExpressionKind::Identifier { declaration_id } = &target.kind {
                        if names.contains_key(&format!("@immutable:{declaration_id}")) {
                            return None; // reassigning a `const`/never-rebound binding
                        }
                        if names.contains_key(&format!("@opt:{declaration_id}")) {
                            return None; // would need `Some(..)`/`None` wrapping of the value
                        }
                    }
                    lines.push(format!(
                        "{prefix}{} = {};",
                        rust_expression(target, names)?,
                        rust_value_expression(value, names)?
                    ))
                }
            }
            StatementKind::For {
                initializer,
                condition,
                update,
                body,
            } => {
                if let Some(initializer) = initializer {
                    push_lines(initializer, indent, lines, names, assigned, return_ty)?;
                }
                let condition = match condition
                    .as_ref()
                    .map(|condition| rust_condition(condition, names))
                {
                    Some(Some(condition)) => condition,
                    Some(None) => return None,
                    None => "true".to_string(),
                };
                lines.push(format!("{prefix}while {condition} {{"));
                push_lines(body, indent + 1, lines, names, assigned, return_ty)?;
                if let Some(update) = update {
                    lines.push(format!(
                        "{}{};",
                        "    ".repeat(indent + 1),
                        rust_expression(update, names)?
                    ));
                }
                lines.push(format!("{prefix}}}"));
            }
            StatementKind::ForEach {
                binding,
                iterable,
                body,
            } => {
                let mut loop_expr = None;
                if let ExpressionKind::Identifier { declaration_id } = &iterable.kind {
                    // Python dicts/sets iterate in insertion order; Rust's HashMap and
                    // HashSet do not, so the observable order would change.
                    if names.contains_key(&format!("@map:{declaration_id}"))
                        || names.contains_key(&format!("@set:{declaration_id}"))
                    {
                        return None;
                    }
                    if names.contains_key(&format!("@iter_copy:{declaration_id}")) {
                        loop_expr = Some(format!(
                            "{}.iter().copied()",
                            rust_expression(iterable, names)?
                        ));
                    } else if names.contains_key(&format!("@iter_clone:{declaration_id}")) {
                        loop_expr = Some(format!(
                            "{}.iter().cloned()",
                            rust_expression(iterable, names)?
                        ));
                    }
                }
                lines.push(format!(
                    "{prefix}for {} in {} {{",
                    binding.name,
                    match loop_expr {
                        Some(loop_expr) => loop_expr,
                        None => rust_expression(iterable, names)?,
                    }
                ));
                push_lines(body, indent + 1, lines, names, assigned, return_ty)?;
                lines.push(format!("{prefix}}}"));
            }
            StatementKind::Break => lines.push(format!("{prefix}break;")),
            StatementKind::Continue => lines.push(format!("{prefix}continue;")),
            // Source-level throws unwind with a marker payload via `resume_unwind` (which
            // skips the panic hook, so nothing is printed) and `try` uses `catch_unwind`,
            // so no function signature changes. The payload is a `&'static str` so the
            // marker is recognized across generated modules.
            StatementKind::Throw { value } => {
                // The thrown value must at least be a valid expression; it is not carried.
                rust_expression(value, names)?;
                lines.push(format!(
                    "{prefix}std::panic::resume_unwind(Box::new(\"universal-throw\"));"
                ));
            }
            StatementKind::Try {
                body,
                catch,
                finally,
            } => {
                if catch.is_none() && finally.is_none() {
                    return None;
                }
                if crate::go_backend::has_escaping_control_flow(body)
                    || catch.as_ref().is_some_and(|c| {
                        crate::go_backend::has_escaping_control_flow(&c.body) && finally.is_some()
                    })
                    || finally
                        .as_ref()
                        .is_some_and(|f| crate::go_backend::has_escaping_control_flow(f))
                {
                    return None;
                }
                // The thrown value is not carried, so a catch body that reads its binding
                // cannot be represented.
                if let Some(binding) = catch.as_ref().and_then(|c| c.binding.as_ref()) {
                    let needle = format!("{:?}", binding.id);
                    if format!("{:?}", catch.as_ref()?.body).contains(&needle) {
                        return None;
                    }
                }
                let marker = "p.downcast_ref::<&'static str>() == Some(&\"universal-throw\")";
                lines.push(format!("{prefix}{{"));
                let inner = "    ".repeat(indent + 1);
                lines.push(format!(
                    "{inner}let uni_body = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {{"
                ));
                push_lines(body, indent + 2, lines, names, assigned, return_ty)?;
                lines.push(format!("{inner}}}));"));
                match finally {
                    None => {
                        let catch = catch.as_ref()?;
                        lines.push(format!("{inner}if let Err(p) = uni_body {{"));
                        lines.push(format!("{inner}    if !({marker}) {{"));
                        lines.push(format!("{inner}        std::panic::resume_unwind(p);"));
                        lines.push(format!("{inner}    }}"));
                        push_lines(&catch.body, indent + 2, lines, names, assigned, return_ty)?;
                        lines.push(format!("{inner}}}"));
                    }
                    Some(finally) => {
                        lines.push(format!("{inner}let uni_after = match uni_body {{"));
                        if let Some(catch) = catch {
                            {
                                lines.push(format!("{inner}    Err(p) if {marker} => {{"));
                                lines.push(format!(
                                    "{inner}        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {{"
                                ));
                                push_lines(
                                    &catch.body,
                                    indent + 4,
                                    lines,
                                    names,
                                    assigned,
                                    return_ty,
                                )?;
                                lines.push(format!("{inner}        }}))"));
                                lines.push(format!("{inner}    }}"));
                            }
                        }
                        lines.push(format!("{inner}    other => other,"));
                        lines.push(format!("{inner}}};"));
                        push_lines(finally, indent + 1, lines, names, assigned, return_ty)?;
                        lines.push(format!("{inner}if let Err(p) = uni_after {{"));
                        lines.push(format!("{inner}    std::panic::resume_unwind(p);"));
                        lines.push(format!("{inner}}}"));
                    }
                }
                lines.push(format!("{prefix}}}"));
            }
            StatementKind::Switch {
                discriminant,
                cases,
            } => {
                if !matches!(
                    discriminant.kind,
                    ExpressionKind::Identifier { .. } | ExpressionKind::Literal { .. }
                ) {
                    return None;
                }
                let discriminant = rust_expression(discriminant, names)?;
                let mut first = true;
                let mut pending: Vec<String> = Vec::new();
                for (index, case) in cases.iter().enumerate() {
                    let is_default = case.test.is_none();
                    if is_default && index + 1 != cases.len() {
                        return None;
                    }
                    if let Some(test) = &case.test {
                        pending.push(format!(
                            "{} == {}",
                            discriminant,
                            rust_expression(test, names)?
                        ));
                        if case.statements.is_empty() {
                            continue;
                        }
                    }
                    let last = case.statements.last().map(|statement| &statement.kind);
                    let ends_with_break = matches!(last, Some(StatementKind::Break));
                    if !is_default
                        && !ends_with_break
                        && !matches!(last, Some(StatementKind::Return { .. }))
                    {
                        return None;
                    }
                    if is_default {
                        lines.push(format!("{prefix}else {{"));
                    } else {
                        let condition = std::mem::take(&mut pending).join(" || ");
                        lines.push(format!(
                            "{prefix}{}if {condition} {{",
                            if first { "" } else { "else " }
                        ));
                    }
                    pending.clear();
                    first = false;
                    let count = if ends_with_break {
                        case.statements.len() - 1
                    } else {
                        case.statements.len()
                    };
                    for statement in &case.statements[..count] {
                        push_lines(statement, indent + 1, lines, names, assigned, return_ty)?;
                    }
                    lines.push(format!("{prefix}}}"));
                }
            }
        }
        Some(())
    }
    push_lines(statement, indent, lines, names, assigned, return_ty)?;
    Some(())
}

fn python_function(
    declaration: &Declaration,
    function: &universal_core::FunctionDeclaration,
    names: &BTreeMap<String, String>,
) -> Result<String, PluginError> {
    let parameters = function
        .parameters
        .iter()
        .map(|parameter| {
            python_type(&parameter.ty, names)
                .map(|ty| format!("{}: {}", parameter.name, ty))
                .ok_or_else(|| {
                    PluginError::Unsupported(format!(
                        "no Python type mapping for parameter `{}` of `{}`",
                        parameter.name, declaration.name
                    ))
                })
        })
        .collect::<Result<Vec<_>, _>>()?
        .join(", ");
    let return_type = python_type(&function.return_type, names).ok_or_else(|| {
        PluginError::Unsupported(format!(
            "no Python return type mapping for `{}`",
            declaration.name
        ))
    })?;
    let mut lines = Vec::new();
    if !function.type_parameters.is_empty() {
        lines.push("from typing import TypeVar".to_string());
        for parameter in &function.type_parameters {
            lines.push(python_type_var(parameter, names)?);
        }
        lines.push(String::new());
    }
    lines.push(format!(
        "{}def {}({parameters}) -> {return_type}:",
        if function.async_ { "async " } else { "" },
        declaration.name
    ));
    let body = function.body.as_ref().ok_or_else(|| {
        PluginError::Unsupported(format!("function `{}` has no body", declaration.name))
    })?;
    if python_object_return_is_unsupported(body, &function.return_type) {
        return Err(PluginError::Unsupported(format!(
            "Python backend cannot return an object literal from class-typed `{}`",
            declaration.name
        )));
    }
    let before = lines.len();
    python_block(body, 1, &mut lines, names).ok_or_else(|| {
        PluginError::Unsupported(format!(
            "no Python statement mapping for the body of `{}`",
            declaration.name
        ))
    })?;
    if lines.len() == before {
        lines.push("    pass".to_string());
    }
    Ok(lines.join("\n"))
}

fn rust_function(
    declaration: &Declaration,
    function: &universal_core::FunctionDeclaration,
    names: &BTreeMap<String, String>,
) -> Result<String, PluginError> {
    if function.async_ {
        return Err(PluginError::Unsupported(format!(
            "Rust backend cannot preserve async semantics for `{}` without generating a runtime",
            declaration.name
        )));
    }
    let body = function.body.as_ref().ok_or_else(|| {
        PluginError::Unsupported(format!("function `{}` has no body", declaration.name))
    })?;
    crate::move_check::check_moves(body, names).map_err(|message| {
        PluginError::Unsupported(format!("in `{}`: {message}", declaration.name))
    })?;
    let mut assigned = std::collections::BTreeSet::new();
    collected_assigned_ids(body, &mut assigned);
    let parameters = function
        .parameters
        .iter()
        .map(|parameter| {
            // Class instances may receive `&mut self` method calls; the extra
            // `mut` is harmless (an `unused_mut` warning at worst).
            let mutability = if assigned.contains(&parameter.id)
                || matches!(parameter.ty.kind, universal_core::TypeRefKind::Named(_))
                || matches!(&parameter.ty.kind, universal_core::TypeRefKind::Generic { base, .. }
                    if matches!(base.kind, universal_core::TypeRefKind::Named(_)))
            {
                "mut "
            } else {
                ""
            };
            rust_parameter_type(&parameter.ty, names)
                .map(|ty| format!("{mutability}{}: {}", parameter.name, ty))
                .ok_or_else(|| {
                    PluginError::Unsupported(format!(
                        "no Rust type mapping for parameter `{}` of `{}`",
                        parameter.name, declaration.name
                    ))
                })
        })
        .collect::<Result<Vec<_>, _>>()?
        .join(", ");
    let return_type = rust_type(&function.return_type, names).ok_or_else(|| {
        PluginError::Unsupported(format!(
            "no Rust return type mapping for `{}`",
            declaration.name
        ))
    })?;
    let generics = if function.type_parameters.is_empty() {
        String::new()
    } else {
        format!(
            "<{}>",
            function
                .type_parameters
                .iter()
                .map(|parameter| rust_bounded(parameter, names, &[]))
                .collect::<Result<Vec<_>, _>>()?
                .join(", ")
        )
    };
    let signature = if return_type == "()" {
        format!(
            "pub {}fn {}{generics}({parameters}) {{",
            if function.async_ { "async " } else { "" },
            declaration.name
        )
    } else {
        format!(
            "pub {}fn {}{generics}({parameters}) -> {return_type} {{",
            if function.async_ { "async " } else { "" },
            declaration.name
        )
    };
    let mut lines = vec![signature];
    let mut local_names = names.clone();
    let mut local_maps = std::collections::BTreeSet::new();
    let mut local_sets = std::collections::BTreeSet::new();
    collected_local_collection_ids(body, &mut local_maps, &mut local_sets);
    for id in local_maps {
        local_names.insert(format!("@localmap:{id}"), String::new());
    }
    for id in local_sets {
        local_names.insert(format!("@localset:{id}"), String::new());
    }
    rust_block(
        body,
        1,
        &mut lines,
        &local_names,
        &assigned,
        Some(&function.return_type),
    )
    .ok_or_else(|| {
        PluginError::Unsupported(format!(
            "no Rust statement mapping for the body of `{}`",
            declaration.name
        ))
    })?;
    lines.push("}".to_string());
    Ok(lines.join("\n"))
}

fn python_method(
    name: &str,
    function: &universal_core::FunctionDeclaration,
    names: &BTreeMap<String, String>,
    indent: usize,
    is_constructor: bool,
) -> Result<Vec<String>, PluginError> {
    let prefix = "    ".repeat(indent);
    let mut parameters = vec!["self".to_string()];
    for parameter in &function.parameters {
        if parameter.name == "this" {
            continue;
        }
        let ty = python_type(&parameter.ty, names).ok_or_else(|| {
            PluginError::Unsupported(format!(
                "no Python type mapping for parameter `{}` of `{name}`",
                parameter.name
            ))
        })?;
        parameters.push(format!("{}: {}", parameter.name, ty));
    }
    let return_type = if is_constructor {
        "None".to_string()
    } else {
        python_type(&function.return_type, names).ok_or_else(|| {
            PluginError::Unsupported(format!("no Python return type mapping for `{name}`"))
        })?
    };
    let mut lines = vec![format!(
        "{prefix}{}def {name}({}) -> {return_type}:",
        if function.async_ { "async " } else { "" },
        parameters.join(", ")
    )];
    let body = function
        .body
        .as_ref()
        .ok_or_else(|| PluginError::Unsupported(format!("method `{name}` has no body")))?;
    if !is_constructor && python_object_return_is_unsupported(body, &function.return_type) {
        return Err(PluginError::Unsupported(format!(
            "Python backend cannot return an object literal from class-typed `{name}`"
        )));
    }
    let before = lines.len();
    python_block(body, indent + 1, &mut lines, names).ok_or_else(|| {
        PluginError::Unsupported(format!("no Python statement mapping for method `{name}`"))
    })?;
    if lines.len() == before {
        lines.push(format!("{}pass", "    ".repeat(indent + 1)));
    }
    Ok(lines)
}

fn interface_signature_parts(
    name: &str,
    function: &universal_core::FunctionDeclaration,
    render: impl Fn(&TypeRef) -> Option<String>,
) -> Result<(Vec<String>, String), PluginError> {
    if function.async_ {
        return Err(PluginError::Unsupported(format!(
            "interface method `{name}` is async, which no backend maps to a bodiless signature"
        )));
    }
    let mut parameters = Vec::new();
    for parameter in &function.parameters {
        let ty = render(&parameter.ty).ok_or_else(|| {
            PluginError::Unsupported(format!(
                "no type mapping for parameter `{}` of interface method `{name}`",
                parameter.name
            ))
        })?;
        parameters.push(format!("{}: {}", parameter.name, ty));
    }
    let return_type = render(&function.return_type).ok_or_else(|| {
        PluginError::Unsupported(format!(
            "no return type mapping for interface method `{name}`"
        ))
    })?;
    Ok((parameters, return_type))
}

fn python_protocol(
    declaration: &Declaration,
    interface: &universal_core::InterfaceDeclaration,
    names: &BTreeMap<String, String>,
) -> Result<Vec<String>, PluginError> {
    for id in &interface.extends {
        if !names.contains_key(&format!("{id}#methods")) {
            return Err(PluginError::Unsupported(format!(
                "interface `{}` extends a declaration that is not an interface",
                declaration.name
            )));
        }
    }
    let mut bases = Vec::new();
    for id in &interface.extends {
        bases.push(names.get(id).cloned().ok_or_else(|| {
            PluginError::Unsupported(format!(
                "unresolved base of interface `{}`",
                declaration.name
            ))
        })?);
    }
    let mut lines = Vec::new();
    let protocol_base = if interface.type_parameters.is_empty() {
        "Protocol".to_string()
    } else {
        lines.push("from typing import TypeVar".to_string());
        for parameter in &interface.type_parameters {
            lines.push(python_type_var(parameter, names)?);
        }
        format!(
            "Protocol[{}]",
            interface
                .type_parameters
                .iter()
                .map(|parameter| parameter.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    bases.push(protocol_base);
    lines.push(format!("class {}({}):", declaration.name, bases.join(", ")));
    let mut empty = true;
    for member in &interface.members {
        let ClassMemberKind::Method(function) = &member.kind else {
            continue;
        };
        let (mut parameters, return_type) =
            interface_signature_parts(&member.name, function, |ty| python_type(ty, names))?;
        parameters.insert(0, "self".to_string());
        lines.push(format!(
            "    def {}({}) -> {return_type}: ...",
            member.name,
            parameters.join(", ")
        ));
        empty = false;
    }
    if empty {
        lines.push("    pass".to_string());
    }
    Ok(lines)
}

fn rust_trait(
    declaration: &Declaration,
    interface: &universal_core::InterfaceDeclaration,
    names: &BTreeMap<String, String>,
) -> Result<Vec<String>, PluginError> {
    for id in &interface.extends {
        if !names.contains_key(&format!("{id}#methods")) {
            return Err(PluginError::Unsupported(format!(
                "interface `{}` extends a declaration that is not an interface",
                declaration.name
            )));
        }
        if names.contains_key(&format!("{id}#typeparams")) {
            return Err(PluginError::Unsupported(format!(
                "generic interface `{}` extends generic interface `{}`; the IR records the base without its type arguments, so no compiling Rust supertrait can be named",
                declaration.name,
                names.get(id).map(String::as_str).unwrap_or(id)
            )));
        }
    }
    let mut supertraits = Vec::new();
    for id in &interface.extends {
        supertraits.push(names.get(id).cloned().ok_or_else(|| {
            PluginError::Unsupported(format!(
                "unresolved base of interface `{}`",
                declaration.name
            ))
        })?);
    }
    // The interface's own parameters are real Rust trait generics; their
    // instantiation for implementors is inferred from the implemented methods
    // (see `rust_class`).
    let generics = if interface.type_parameters.is_empty() {
        String::new()
    } else {
        format!(
            "<{}>",
            interface
                .type_parameters
                .iter()
                .map(|parameter| rust_bounded(parameter, names, &[]))
                .collect::<Result<Vec<_>, _>>()?
                .join(", ")
        )
    };
    let header = if supertraits.is_empty() {
        format!("pub trait {}{generics} {{", declaration.name)
    } else {
        format!(
            "pub trait {}{generics}: {} {{",
            declaration.name,
            supertraits.join(" + ")
        )
    };
    let mut lines = vec![header];
    for member in &interface.members {
        let ClassMemberKind::Method(function) = &member.kind else {
            continue;
        };
        let (mut parameters, return_type) =
            interface_signature_parts(&member.name, function, |ty| rust_type(ty, names))?;
        parameters.insert(0, "&self".to_string());
        if return_type == "()" {
            lines.push(format!(
                "    fn {}({});",
                member.name,
                parameters.join(", ")
            ));
        } else {
            lines.push(format!(
                "    fn {}({}) -> {return_type};",
                member.name,
                parameters.join(", ")
            ));
        }
    }
    lines.push("}".to_string());
    Ok(lines)
}

fn python_class(
    declaration: &Declaration,
    class: &universal_core::ClassDeclaration,
    names: &BTreeMap<String, String>,
) -> Result<Vec<String>, PluginError> {
    let bases = class
        .extends
        .iter()
        .map(|id| {
            names.get(id).cloned().ok_or_else(|| {
                PluginError::Unsupported(format!(
                    "unresolved Python base type for `{}`",
                    declaration.name
                ))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let constructor = class.members.iter().find_map(|member| match &member.kind {
        ClassMemberKind::Constructor(function) => Some(function),
        _ => None,
    });
    let fields = class
        .members
        .iter()
        .filter_map(|member| match &member.kind {
            ClassMemberKind::Field { ty, optional } => Some((member.name.as_str(), ty, *optional)),
            _ => None,
        })
        .collect::<Vec<_>>();

    let mut lines = Vec::new();
    let mut generic_base = None;
    if !class.type_parameters.is_empty() {
        lines.push("from typing import Generic, TypeVar".to_string());
        for parameter in &class.type_parameters {
            lines.push(python_type_var(parameter, names)?);
        }
        generic_base = Some(format!(
            "Generic[{}]",
            class
                .type_parameters
                .iter()
                .map(|parameter| parameter.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if constructor.is_none() && bases.is_empty() {
        lines.push("@dataclass".to_string());
    }
    if constructor.is_none() && !bases.is_empty() && !fields.is_empty() {
        return Err(PluginError::Unsupported(format!(
            "Python backend requires an explicit constructor for `{}` because it inherits from another declaration",
            declaration.name
        )));
    }
    let mut header = format!("class {}", declaration.name);
    let header_bases = bases
        .iter()
        .cloned()
        .chain(generic_base)
        .collect::<Vec<_>>();
    if !header_bases.is_empty() {
        header.push_str(&format!("({})", header_bases.join(", ")));
    }
    lines.push(format!("{header}:"));
    let mut has_body = false;
    for (name, ty, optional) in &fields {
        let ty = python_type(ty, names).ok_or_else(|| {
            PluginError::Unsupported(format!(
                "no Python type mapping for {}.{name}",
                declaration.name
            ))
        })?;
        has_body = true;
        if *optional {
            lines.push(format!("    {name}: {ty} | None = None"));
        } else {
            lines.push(format!("    {name}: {ty}"));
        }
    }
    if let Some(function) = constructor {
        has_body = true;
        let mut method = python_method("__init__", function, names, 1, true)?;
        let assignments = function
            .parameters
            .iter()
            .filter(|parameter| fields.iter().any(|(name, _, _)| *name == parameter.name))
            .map(|parameter| format!("        self.{0} = {0}", parameter.name))
            .collect::<Vec<_>>();
        if !assignments.is_empty() {
            if method.last().map(String::as_str) == Some("        pass") {
                method.pop();
            }
            // Parameter properties are initialized before the constructor body.
            for (offset, assignment) in assignments.into_iter().enumerate() {
                method.insert(1 + offset, assignment);
            }
        }
        lines.extend(method);
    }
    for member in &class.members {
        if let ClassMemberKind::Method(function) = &member.kind {
            has_body = true;
            lines.extend(python_method(&member.name, function, names, 1, false)?);
        }
    }
    if !has_body {
        lines.push("    pass".to_string());
    }
    Ok(lines)
}

fn assigns_field(statement: &Statement) -> bool {
    match &statement.kind {
        StatementKind::Block { statements } => statements.iter().any(assigns_field),
        StatementKind::Assignment { target, .. } => {
            matches!(&target.kind, ExpressionKind::Member { .. })
        }
        StatementKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            assigns_field(then_branch)
                || else_branch
                    .as_ref()
                    .is_some_and(|branch| assigns_field(branch))
        }
        StatementKind::While { body, .. }
        | StatementKind::For { body, .. }
        | StatementKind::ForEach { body, .. } => assigns_field(body),
        StatementKind::Try {
            body,
            catch,
            finally,
        } => {
            assigns_field(body)
                || catch
                    .as_ref()
                    .is_some_and(|catch| assigns_field(&catch.body))
                || finally
                    .as_ref()
                    .is_some_and(|finally| assigns_field(finally))
        }
        StatementKind::Switch { cases, .. } => cases
            .iter()
            .any(|case| case.statements.iter().any(assigns_field)),
        _ => false,
    }
}

fn rust_method(
    name: &str,
    function: &universal_core::FunctionDeclaration,
    names: &BTreeMap<String, String>,
    indent: usize,
) -> Result<Vec<String>, PluginError> {
    if function.async_ {
        return Err(PluginError::Unsupported(format!(
            "Rust backend cannot preserve async semantics for method `{name}` without generating a runtime"
        )));
    }
    let prefix = "    ".repeat(indent);
    // A method that assigns fields needs exclusive access to its receiver.
    let mutates_fields = function.body.as_ref().is_some_and(assigns_field);
    let receiver = if mutates_fields { "&mut self" } else { "&self" };
    let mut parameters = vec![receiver.to_string()];
    for parameter in &function.parameters {
        if parameter.name == "this" {
            continue;
        }
        let ty = rust_parameter_type(&parameter.ty, names).ok_or_else(|| {
            PluginError::Unsupported(format!(
                "no Rust type mapping for parameter `{}` of `{name}`",
                parameter.name
            ))
        })?;
        parameters.push(format!("{}: {}", parameter.name, ty));
    }
    let return_type = rust_type(&function.return_type, names).ok_or_else(|| {
        PluginError::Unsupported(format!("no Rust return type mapping for `{name}`"))
    })?;
    let async_prefix = if function.async_ { "async " } else { "" };
    let mut lines = if return_type == "()" {
        vec![format!(
            "{prefix}pub {async_prefix}fn {name}({}) {{",
            parameters.join(", ")
        )]
    } else {
        vec![format!(
            "{prefix}pub {async_prefix}fn {name}({}) -> {return_type} {{",
            parameters.join(", ")
        )]
    };
    let body = function
        .body
        .as_ref()
        .ok_or_else(|| PluginError::Unsupported(format!("method `{name}` has no body")))?;
    crate::move_check::check_moves(body, names)
        .map_err(|message| PluginError::Unsupported(format!("in method `{name}`: {message}")))?;
    let mut assigned = std::collections::BTreeSet::new();
    collected_assigned_ids(body, &mut assigned);
    let mut local_names = names.clone();
    let mut local_maps = std::collections::BTreeSet::new();
    let mut local_sets = std::collections::BTreeSet::new();
    collected_local_collection_ids(body, &mut local_maps, &mut local_sets);
    for id in local_maps {
        local_names.insert(format!("@localmap:{id}"), String::new());
    }
    for id in local_sets {
        local_names.insert(format!("@localset:{id}"), String::new());
    }
    rust_block(
        body,
        indent + 1,
        &mut lines,
        &local_names,
        &assigned,
        Some(&function.return_type),
    )
    .ok_or_else(|| {
        PluginError::Unsupported(format!("no Rust statement mapping for method `{name}`"))
    })?;
    lines.push(format!("{prefix}}}"));
    Ok(lines)
}

/// Structural type equality that ignores source spans.
fn same_type_shape(left: &TypeRef, right: &TypeRef) -> bool {
    match (&left.kind, &right.kind) {
        (TypeRefKind::Primitive(a), TypeRefKind::Primitive(b)) => a == b,
        (TypeRefKind::Named(a), TypeRefKind::Named(b)) => a == b,
        (TypeRefKind::Array(a), TypeRefKind::Array(b)) => same_type_shape(a, b),
        (TypeRefKind::Optional(a), TypeRefKind::Optional(b)) => same_type_shape(a, b),
        (TypeRefKind::Tuple(a), TypeRefKind::Tuple(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_type_shape(x, y))
        }
        (
            TypeRefKind::Function {
                parameters: ap,
                result: ar,
            },
            TypeRefKind::Function {
                parameters: bp,
                result: br,
            },
        ) => {
            ap.len() == bp.len()
                && ap.iter().zip(bp).all(|(x, y)| same_type_shape(x, y))
                && same_type_shape(ar, br)
        }
        (TypeRefKind::Union(a), TypeRefKind::Union(b))
        | (TypeRefKind::Intersection(a), TypeRefKind::Intersection(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_type_shape(x, y))
        }
        (
            TypeRefKind::Generic {
                base: ab,
                arguments: aa,
            },
            TypeRefKind::Generic {
                base: bb,
                arguments: ba,
            },
        ) => {
            same_type_shape(ab, bb)
                && aa.len() == ba.len()
                && aa.iter().zip(ba).all(|(x, y)| same_type_shape(x, y))
        }
        (TypeRefKind::Map { key: ak, value: av }, TypeRefKind::Map { key: bk, value: bv }) => {
            same_type_shape(ak, bk) && same_type_shape(av, bv)
        }
        (TypeRefKind::Set(a), TypeRefKind::Set(b)) => same_type_shape(a, b),
        _ => false,
    }
}

/// Solves interface type parameters against a concrete implementation.
///
/// `pattern` comes from the interface method (a type parameter is a `Named`
/// reference to the parameter's declaration ID); `concrete` comes from the
/// implementing class method. A consistent solution is required: the same
/// parameter bound to two different shapes refuses.
fn bind_type_parameter(
    pattern: &TypeRef,
    concrete: &TypeRef,
    parameters: &std::collections::BTreeSet<String>,
    bindings: &mut BTreeMap<String, TypeRef>,
) -> bool {
    if let TypeRefKind::Named(id) = &pattern.kind {
        if parameters.contains(id) {
            return match bindings.get(id) {
                Some(existing) => same_type_shape(existing, concrete),
                None => {
                    bindings.insert(id.clone(), concrete.clone());
                    true
                }
            };
        }
    }
    match (&pattern.kind, &concrete.kind) {
        (TypeRefKind::Array(a), TypeRefKind::Array(b))
        | (TypeRefKind::Optional(a), TypeRefKind::Optional(b)) => {
            bind_type_parameter(a, b, parameters, bindings)
        }
        (TypeRefKind::Tuple(a), TypeRefKind::Tuple(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(x, y)| bind_type_parameter(x, y, parameters, bindings))
        }
        (TypeRefKind::Union(a), TypeRefKind::Union(b))
        | (TypeRefKind::Intersection(a), TypeRefKind::Intersection(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(x, y)| bind_type_parameter(x, y, parameters, bindings))
        }
        (
            TypeRefKind::Generic {
                base: ab,
                arguments: aa,
            },
            TypeRefKind::Generic {
                base: bb,
                arguments: ba,
            },
        ) => {
            bind_type_parameter(ab, bb, parameters, bindings)
                && aa.len() == ba.len()
                && aa
                    .iter()
                    .zip(ba)
                    .all(|(x, y)| bind_type_parameter(x, y, parameters, bindings))
        }
        (TypeRefKind::Map { key: ak, value: av }, TypeRefKind::Map { key: bk, value: bv }) => {
            bind_type_parameter(ak, bk, parameters, bindings)
                && bind_type_parameter(av, bv, parameters, bindings)
        }
        (TypeRefKind::Set(a), TypeRefKind::Set(b)) => {
            bind_type_parameter(a, b, parameters, bindings)
        }
        _ => same_type_shape(pattern, concrete),
    }
}

/// Infers the type arguments of one implemented generic interface from the
/// class methods, in the interface's declaration order.
fn infer_trait_arguments(
    interface: &universal_core::InterfaceDeclaration,
    class: &universal_core::ClassDeclaration,
    trait_name: &str,
    class_name: &str,
    names: &BTreeMap<String, String>,
) -> Result<String, PluginError> {
    if interface.type_parameters.is_empty() {
        return Ok(String::new());
    }
    let parameters = interface
        .type_parameters
        .iter()
        .map(|parameter| parameter.id.clone())
        .collect::<std::collections::BTreeSet<_>>();
    let mut bindings = BTreeMap::new();
    for member in &interface.members {
        let ClassMemberKind::Method(signature) = &member.kind else {
            continue;
        };
        let Some(implementation) = class.members.iter().find_map(|candidate| {
            if candidate.name != member.name {
                return None;
            }
            match &candidate.kind {
                ClassMemberKind::Method(function) => Some(function),
                _ => None,
            }
        }) else {
            continue;
        };
        let signature_parameters = signature
            .parameters
            .iter()
            .filter(|parameter| parameter.name != "this");
        let implementation_parameters = implementation
            .parameters
            .iter()
            .filter(|parameter| parameter.name != "this");
        for (pattern, concrete) in signature_parameters.zip(implementation_parameters) {
            bind_type_parameter(&pattern.ty, &concrete.ty, &parameters, &mut bindings);
        }
        bind_type_parameter(
            &signature.return_type,
            &implementation.return_type,
            &parameters,
            &mut bindings,
        );
    }
    let arguments = interface
        .type_parameters
        .iter()
        .map(|parameter| {
            bindings
                .get(&parameter.id)
                .and_then(|ty| rust_type(ty, names))
                .ok_or_else(|| {
                    PluginError::Unsupported(format!(
                        "cannot infer type argument `{}` of generic interface `{trait_name}` implemented by `{class_name}`: the implementing methods never determine it",
                        parameter.name
                    ))
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(format!("<{}>", arguments.join(", ")))
}

fn rust_class(
    declaration: &Declaration,
    class: &universal_core::ClassDeclaration,
    names: &BTreeMap<String, String>,
    interfaces: &BTreeMap<String, &universal_core::InterfaceDeclaration>,
) -> Result<Vec<String>, PluginError> {
    if !class.extends.is_empty() {
        return Err(PluginError::Unsupported(format!(
            "Rust backend cannot preserve class inheritance for `{}`",
            declaration.name
        )));
    }
    let fields = class
        .members
        .iter()
        .filter_map(|member| match &member.kind {
            ClassMemberKind::Field { ty, optional } => Some((member.name.as_str(), ty, *optional)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let constructor = class.members.iter().find_map(|member| match &member.kind {
        ClassMemberKind::Constructor(function) => Some(function),
        _ => None,
    });
    if let Some(function) = constructor {
        if function
            .body
            .as_ref()
            .is_some_and(|body| !matches!(&body.kind, StatementKind::Block { statements } if statements.is_empty()))
        {
            return Err(PluginError::Unsupported(format!(
                "Rust backend cannot preserve the constructor body of `{}`",
                declaration.name
            )));
        }
        let parameters = function
            .parameters
            .iter()
            .map(|parameter| parameter.name.as_str())
            .collect::<Vec<_>>();
        if fields.iter().any(|(name, _, _)| !parameters.contains(name)) {
            return Err(PluginError::Unsupported(format!(
                "Rust backend requires constructor parameters to match the fields of `{}`",
                declaration.name
            )));
        }
    }

    if !class.type_parameters.is_empty() && !class.implements.is_empty() {
        return Err(PluginError::Unsupported(format!(
            "Rust backend cannot yet combine generics with interface implementation for `{}`",
            declaration.name
        )));
    }
    let generics = if class.type_parameters.is_empty() {
        String::new()
    } else {
        format!(
            "<{}>",
            class
                .type_parameters
                .iter()
                .map(|parameter| parameter.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let mut lines = vec![
        "#[derive(Debug, Clone, PartialEq)]".to_string(),
        format!("pub struct {}{generics} {{", declaration.name),
    ];
    for (name, ty, optional) in &fields {
        let ty = rust_type(ty, names).ok_or_else(|| {
            PluginError::Unsupported(format!(
                "no Rust type mapping for {}.{name}",
                declaration.name
            ))
        })?;
        if *optional {
            lines.push(format!("    pub {name}: Option<{ty}>,"));
        } else {
            lines.push(format!("    pub {name}: {ty},"));
        }
    }
    lines.push("}".to_string());
    lines.push(String::new());
    let impl_generics = if class.type_parameters.is_empty() {
        String::new()
    } else {
        format!(
            "<{}>",
            class
                .type_parameters
                .iter()
                .map(|parameter| rust_bounded(parameter, names, &["Clone"]))
                .collect::<Result<Vec<_>, _>>()?
                .join(", ")
        )
    };
    lines.push(format!(
        "impl{impl_generics} {}{generics} {{",
        declaration.name
    ));

    let parameters = match constructor {
        Some(function) => function
            .parameters
            .iter()
            .filter(|parameter| parameter.name != "this")
            .map(|parameter| {
                let ty = rust_type(&parameter.ty, names).ok_or_else(|| {
                    PluginError::Unsupported(format!(
                        "no Rust type mapping for constructor parameter `{}`",
                        parameter.name
                    ))
                })?;
                Ok(format!("{}: {}", parameter.name, ty))
            })
            .collect::<Result<Vec<_>, PluginError>>()?,
        None => fields
            .iter()
            .map(|(name, ty, optional)| {
                let ty = rust_type(ty, names).ok_or_else(|| {
                    PluginError::Unsupported(format!("no Rust type mapping for field `{name}`"))
                })?;
                Ok(if *optional {
                    format!("{name}: Option<{ty}>")
                } else {
                    format!("{name}: {ty}")
                })
            })
            .collect::<Result<Vec<_>, PluginError>>()?,
    };
    lines.push(format!(
        "    pub fn new({}) -> Self {{",
        parameters.join(", ")
    ));
    if fields.is_empty() {
        lines.push("        Self {}".to_string());
    } else {
        lines.push("        Self {".to_string());
        for (name, _, _) in &fields {
            lines.push(format!("            {name},"));
        }
        lines.push("        }".to_string());
    }
    lines.push("    }".to_string());
    // Methods promised by an implemented interface move into `impl Trait for Type`.
    let mut trait_impls: Vec<(String, std::collections::BTreeSet<String>)> = Vec::new();
    let mut implemented: Vec<String> = Vec::new();
    fn add_with_supers(id: &str, names: &BTreeMap<String, String>, out: &mut Vec<String>) {
        if out.iter().any(|existing| existing == id) {
            return;
        }
        if let Some(supers) = names.get(&format!("{id}#extends")) {
            for parent in supers.split(',').filter(|part| !part.is_empty()) {
                add_with_supers(parent, names, out);
            }
        }
        out.push(id.to_string());
    }
    for id in &class.implements {
        add_with_supers(id, names, &mut implemented);
    }
    for id in &implemented {
        let trait_name = names.get(id).ok_or_else(|| {
            PluginError::Unsupported(format!(
                "unresolved interface implemented by `{}`",
                declaration.name
            ))
        })?;
        let methods = names
            .get(&format!("{id}#methods"))
            .map(|joined| {
                joined
                    .split(',')
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .ok_or_else(|| {
                PluginError::Unsupported(format!(
                    "`{}` implements `{trait_name}`, which is not an interface the Rust backend can emit as a trait",
                    declaration.name
                ))
            })?;
        // A generic trait must be named with its instantiation. The IR drops the
        // explicit arguments at `implements`, so they are solved from the
        // implementing method signatures.
        let instantiation = match interfaces.get(id) {
            Some(interface) => {
                infer_trait_arguments(interface, class, trait_name, &declaration.name, names)?
            }
            None => String::new(),
        };
        trait_impls.push((format!("{trait_name}{instantiation}"), methods));
    }
    let in_trait = |name: &str| {
        trait_impls
            .iter()
            .any(|(_, methods)| methods.contains(name))
    };
    for member in &class.members {
        if let ClassMemberKind::Method(function) = &member.kind {
            if !in_trait(&member.name) {
                lines.extend(rust_method(&member.name, function, names, 1)?);
            }
        }
    }
    lines.push("}".to_string());
    for (trait_name, methods) in &trait_impls {
        lines.push(String::new());
        lines.push(format!("impl {trait_name} for {} {{", declaration.name));
        for member in &class.members {
            let ClassMemberKind::Method(function) = &member.kind else {
                continue;
            };
            if !methods.contains(&member.name) {
                continue;
            }
            if function.body.as_ref().is_some_and(assigns_field) {
                return Err(PluginError::Unsupported(format!(
                    "method `{}` of `{}` assigns fields but implements interface `{trait_name}`, whose `&self` signature cannot allow that",
                    member.name, declaration.name
                )));
            }
            let mut method = rust_method(&member.name, function, names, 1)?;
            if let Some(first) = method.first_mut() {
                *first = first.replacen("pub ", "", 1);
            }
            lines.extend(method);
        }
        lines.push("}".to_string());
    }
    Ok(lines)
}

fn order_python_declarations(
    declarations: &mut Vec<&Declaration>,
    names: &BTreeMap<String, String>,
) -> Result<(), PluginError> {
    let mut bases = BTreeMap::<&str, Vec<&str>>::new();
    for declaration in declarations.iter() {
        let extends = match &declaration.kind {
            DeclarationKind::Class(class) => Some(&class.extends),
            DeclarationKind::Interface(interface) => Some(&interface.extends),
            _ => None,
        };
        if let Some(extends) = extends {
            for base in extends {
                if let Some(base_name) = names.get(base) {
                    bases
                        .entry(declaration.name.as_str())
                        .or_default()
                        .push(base_name);
                }
            }
        }
    }
    let mut emitted = std::collections::BTreeSet::new();
    let mut remaining = declarations.clone();
    let mut ordered = Vec::with_capacity(declarations.len());
    while !remaining.is_empty() {
        let position = remaining
            .iter()
            .position(|declaration| {
                bases
                    .get(declaration.name.as_str())
                    .is_none_or(|bases| bases.iter().all(|base| emitted.contains(*base)))
            })
            .ok_or_else(|| {
                PluginError::Unsupported(
                    "cyclic class inheritance cannot be emitted as Python classes".to_string(),
                )
            })?;
        let declaration = remaining.remove(position);
        emitted.insert(declaration.name.clone());
        ordered.push(declaration);
    }
    *declarations = ordered;
    Ok(())
}

fn module_relative_path(source_id: &str, extension: &str) -> Result<String, PluginError> {
    let path = std::path::Path::new(source_id);
    let mut components = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => {
                components.push(part.to_string_lossy().to_string())
            }
            _ => {
                return Err(PluginError::InvalidInput(format!(
                    "source path is not a safe relative path: {source_id}"
                )))
            }
        }
    }
    let file_name = components.pop().ok_or_else(|| {
        PluginError::InvalidInput(format!("source path has no file name: {source_id}"))
    })?;
    let stem = file_name
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(&file_name);
    components.push(format!("{stem}.{extension}"));
    Ok(components.join("/"))
}

fn module_symbols(ir: &SemanticIr) -> BTreeMap<String, (String, String)> {
    let mut symbols = BTreeMap::new();
    for module in &ir.modules {
        for declaration in &module.declarations {
            symbols.insert(
                declaration.id.clone(),
                (module.name.clone(), declaration.name.clone()),
            );
        }
    }
    symbols
}

fn collect_type_references(ty: &TypeRef, references: &mut std::collections::BTreeSet<String>) {
    match &ty.kind {
        TypeRefKind::Named(id) => {
            references.insert(id.clone());
        }
        TypeRefKind::Array(inner) | TypeRefKind::Optional(inner) => {
            collect_type_references(inner, references)
        }
        TypeRefKind::Tuple(items) => {
            for item in items {
                collect_type_references(item, references);
            }
        }
        TypeRefKind::Union(variants) | TypeRefKind::Intersection(variants) => {
            for variant in variants {
                collect_type_references(variant, references);
            }
        }
        TypeRefKind::Generic { base, arguments } => {
            collect_type_references(base, references);
            for argument in arguments {
                collect_type_references(argument, references);
            }
        }
        TypeRefKind::Map { key, value } => {
            collect_type_references(key, references);
            collect_type_references(value, references);
        }
        TypeRefKind::Set(element) => collect_type_references(element, references),
        TypeRefKind::Function { parameters, result } => {
            for parameter in parameters {
                collect_type_references(parameter, references);
            }
            collect_type_references(result, references);
        }
        TypeRefKind::Primitive(_) => {}
    }
}

fn collect_expression_references(
    expression: &Expression,
    references: &mut std::collections::BTreeSet<String>,
) {
    match &expression.kind {
        ExpressionKind::Literal { .. } => {}
        ExpressionKind::Identifier { declaration_id } => {
            references.insert(declaration_id.clone());
        }
        ExpressionKind::Call { callee, arguments } => {
            collect_expression_references(callee, references);
            for argument in arguments {
                collect_expression_references(argument, references);
            }
        }
        ExpressionKind::Binary { left, right, .. } => {
            collect_expression_references(left, references);
            collect_expression_references(right, references);
        }
        ExpressionKind::Member { target, .. } => collect_expression_references(target, references),
        ExpressionKind::Unary { operand, .. } => collect_expression_references(operand, references),
        ExpressionKind::Index { target, index } => {
            collect_expression_references(target, references);
            collect_expression_references(index, references);
        }
        ExpressionKind::Await { value } | ExpressionKind::Length { value, .. } => {
            collect_expression_references(value, references)
        }
        ExpressionKind::Array { elements } => {
            for element in elements {
                collect_expression_references(element, references);
            }
        }
        ExpressionKind::Object { entries } => {
            for entry in entries {
                collect_expression_references(&entry.value, references);
            }
        }
        ExpressionKind::Map { entries } => {
            for entry in entries {
                collect_expression_references(&entry.key, references);
                collect_expression_references(&entry.value, references);
            }
        }
        ExpressionKind::Set { elements } => {
            for element in elements {
                collect_expression_references(element, references);
            }
        }
        ExpressionKind::Contains {
            collection, value, ..
        } => {
            collect_expression_references(collection, references);
            collect_expression_references(value, references);
        }
        ExpressionKind::MapGet { collection, key } => {
            collect_expression_references(collection, references);
            collect_expression_references(key, references);
        }
        ExpressionKind::SetInsert { collection, value } => {
            collect_expression_references(collection, references);
            collect_expression_references(value, references);
        }
        ExpressionKind::CollectionDelete {
            collection, value, ..
        } => {
            collect_expression_references(collection, references);
            collect_expression_references(value, references);
        }
        ExpressionKind::CollectionClear { collection } => {
            collect_expression_references(collection, references);
        }
        ExpressionKind::New { callee, arguments } => {
            collect_expression_references(callee, references);
            for argument in arguments {
                collect_expression_references(argument, references);
            }
        }
        ExpressionKind::Conditional {
            condition,
            then_value,
            else_value,
        } => {
            collect_expression_references(condition, references);
            collect_expression_references(then_value, references);
            collect_expression_references(else_value, references);
        }
        ExpressionKind::Lambda { parameters, body } => {
            for parameter in parameters {
                collect_type_references(&parameter.ty, references);
            }
            collect_expression_references(body, references);
        }
    }
}

fn collect_statement_references(
    statement: &Statement,
    references: &mut std::collections::BTreeSet<String>,
) {
    match &statement.kind {
        StatementKind::Block { statements } => {
            for statement in statements {
                collect_statement_references(statement, references);
            }
        }
        StatementKind::Let {
            binding,
            initializer,
        } => {
            if let Some(ty) = &binding.ty {
                collect_type_references(ty, references);
            }
            if let Some(initializer) = initializer {
                collect_expression_references(initializer, references);
            }
        }
        StatementKind::Expression { expression } => {
            collect_expression_references(expression, references)
        }
        StatementKind::Return { value } => {
            if let Some(value) = value {
                collect_expression_references(value, references);
            }
        }
        StatementKind::If {
            condition,
            then_branch,
            else_branch,
        } => {
            collect_expression_references(condition, references);
            collect_statement_references(then_branch, references);
            if let Some(branch) = else_branch {
                collect_statement_references(branch, references);
            }
        }
        StatementKind::While { condition, body } => {
            collect_expression_references(condition, references);
            collect_statement_references(body, references);
        }
        StatementKind::Assignment { target, value } => {
            collect_expression_references(target, references);
            collect_expression_references(value, references);
        }
        StatementKind::For {
            initializer,
            condition,
            update,
            body,
        } => {
            if let Some(initializer) = initializer {
                collect_statement_references(initializer, references);
            }
            if let Some(condition) = condition {
                collect_expression_references(condition, references);
            }
            if let Some(update) = update {
                collect_expression_references(update, references);
            }
            collect_statement_references(body, references);
        }
        StatementKind::ForEach {
            binding,
            iterable,
            body,
        } => {
            if let Some(ty) = &binding.ty {
                collect_type_references(ty, references);
            }
            collect_expression_references(iterable, references);
            collect_statement_references(body, references);
        }
        StatementKind::Throw { value } => collect_expression_references(value, references),
        StatementKind::Try {
            body,
            catch,
            finally,
        } => {
            collect_statement_references(body, references);
            if let Some(catch) = catch {
                if let Some(binding) = &catch.binding {
                    if let Some(ty) = &binding.ty {
                        collect_type_references(ty, references);
                    }
                }
                collect_statement_references(&catch.body, references);
            }
            if let Some(finally) = finally {
                collect_statement_references(finally, references);
            }
        }
        StatementKind::Switch {
            discriminant,
            cases,
        } => {
            collect_expression_references(discriminant, references);
            for case in cases {
                if let Some(test) = &case.test {
                    collect_expression_references(test, references);
                }
                for statement in &case.statements {
                    collect_statement_references(statement, references);
                }
            }
        }
        StatementKind::Break | StatementKind::Continue => {}
    }
}

fn collect_declaration_references(
    declaration: &Declaration,
    references: &mut std::collections::BTreeSet<String>,
) {
    match &declaration.kind {
        DeclarationKind::Function(function) => {
            for parameter in &function.parameters {
                collect_type_references(&parameter.ty, references);
            }
            collect_type_references(&function.return_type, references);
            if let Some(body) = &function.body {
                collect_statement_references(body, references);
            }
        }
        DeclarationKind::Variable(variable) => {
            collect_type_references(&variable.ty, references);
            if let Some(initializer) = &variable.initializer {
                collect_expression_references(initializer, references);
            }
        }
        DeclarationKind::Type(ty) => match &ty.definition {
            TypeDefinition::Alias { target } => collect_type_references(target, references),
            TypeDefinition::Struct { fields } => {
                for field in fields {
                    collect_type_references(&field.ty, references);
                }
            }
            TypeDefinition::Enum { variants } => {
                for variant in variants {
                    for field in &variant.fields {
                        collect_type_references(&field.ty, references);
                    }
                }
            }
        },
        DeclarationKind::Interface(interface) => {
            for base in &interface.extends {
                references.insert(base.clone());
            }
            for member in &interface.members {
                if let ClassMemberKind::Method(function) = &member.kind {
                    for parameter in &function.parameters {
                        collect_type_references(&parameter.ty, references);
                    }
                    collect_type_references(&function.return_type, references);
                }
            }
        }
        DeclarationKind::Class(class) => {
            for base in class.extends.iter().chain(class.implements.iter()) {
                references.insert(base.clone());
            }
            for member in &class.members {
                match &member.kind {
                    ClassMemberKind::Field { ty, .. } => collect_type_references(ty, references),
                    ClassMemberKind::Method(function) | ClassMemberKind::Constructor(function) => {
                        for parameter in &function.parameters {
                            collect_type_references(&parameter.ty, references);
                        }
                        collect_type_references(&function.return_type, references);
                        if let Some(body) = &function.body {
                            collect_statement_references(body, references);
                        }
                    }
                }
            }
        }
    }
}

fn python_import_statement(source: &str, target: &str) -> String {
    let source_components = source.split('/').collect::<Vec<_>>();
    let source_package = &source_components[..source_components.len().saturating_sub(1)];
    let target_components = target.split('/').collect::<Vec<_>>();
    let (target_file, target_package) = target_components
        .split_last()
        .expect("target path always has a file component");
    let common = source_package
        .iter()
        .zip(target_package.iter())
        .take_while(|(left, right)| left == right)
        .count();
    let dots = source_package.len() - common + 1;
    let mut remainder = target_package[common..].to_vec();
    remainder.push(target_file.strip_suffix(".py").unwrap_or(target_file));
    format!("from {}{}", ".".repeat(dots), remainder.join("."))
}

fn emit_python_declaration(
    declaration: &Declaration,
    names: &BTreeMap<String, String>,
    lines: &mut Vec<String>,
) -> Result<(), PluginError> {
    match &declaration.kind {
        DeclarationKind::Type(ty) => match &ty.definition {
            TypeDefinition::Struct { fields } => {
                lines.push("@dataclass".to_string());
                lines.push(format!("class {}:", declaration.name));
                if fields.is_empty() {
                    lines.push("    pass".to_string());
                }
                for field in fields {
                    let ty = python_type(&field.ty, names).ok_or_else(|| {
                        PluginError::Unsupported(format!(
                            "no Python type mapping for {}.{}",
                            declaration.name, field.name
                        ))
                    })?;
                    if field.optional {
                        lines.push(format!("    {}: {} | None = None", field.name, ty));
                    } else {
                        lines.push(format!("    {}: {}", field.name, ty));
                    }
                }
            }
            TypeDefinition::Alias { target } => {
                let ty = python_type(target, names).ok_or_else(|| {
                    PluginError::Unsupported(format!(
                        "no Python type mapping for alias `{}`",
                        declaration.name
                    ))
                })?;
                lines.push(format!("{} = {}", declaration.name, ty));
            }
            TypeDefinition::Enum { variants } => {
                lines.push(format!("class {}(Enum):", declaration.name));
                if variants.is_empty() {
                    lines.push("    pass".to_string());
                }
                for variant in variants {
                    if !variant.fields.is_empty() {
                        return Err(PluginError::Unsupported(format!(
                            "enum variant `{}::{}` carries fields that the Python backend cannot emit",
                            declaration.name, variant.name
                        )));
                    }
                    lines.push(format!("    {} = auto()", variant.name));
                }
            }
        },
        DeclarationKind::Function(function) => {
            // Synthetic `__some` constructor marker from the Rust frontend:
            // recognized inline by the backends, never emitted as a function.
            if declaration.name == "__some" {
                return Ok(());
            }
            lines.push(python_function(declaration, function, names)?);
        }
        DeclarationKind::Class(class) => {
            lines.extend(python_class(declaration, class, names)?);
        }
        DeclarationKind::Interface(interface) => {
            lines.extend(python_protocol(declaration, interface, names)?);
        }
        DeclarationKind::Variable(variable) => {
            let ty = python_type(&variable.ty, names).ok_or_else(|| {
                PluginError::Unsupported(format!(
                    "no Python type mapping for module constant `{}`",
                    declaration.name
                ))
            })?;
            match &variable.initializer {
                Some(initializer) => lines.push(format!(
                    "{}: {} = {}",
                    declaration.name,
                    ty,
                    python_expression(initializer, names).ok_or_else(|| {
                        PluginError::Unsupported(format!(
                            "no Python expression mapping for module constant `{}`",
                            declaration.name
                        ))
                    })?
                )),
                None => lines.push(format!("{}: {}", declaration.name, ty)),
            }
        }
    }
    Ok(())
}

const PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

const RUST_KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "do", "dyn",
    "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl", "in", "let",
    "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref", "return",
    "static", "struct", "trait", "true", "try", "type", "typeof", "union", "unsafe", "unsized",
    "use", "virtual", "where", "while", "yield",
];

/// Source identifiers that are reserved words in the target get a spelling the target
/// accepts (TypeScript allows `loop`, `from`, `type`, ... as names; Rust and Python do not).
fn python_safe_name(name: &str) -> String {
    if PYTHON_KEYWORDS.contains(&name) {
        format!("{name}_")
    } else {
        name.to_string()
    }
}

fn rust_safe_name(name: &str) -> String {
    if matches!(name, "self" | "Self" | "super" | "crate" | "_") {
        format!("{name}_")
    } else if RUST_KEYWORDS.contains(&name) {
        format!("r#{name}")
    } else {
        name.to_string()
    }
}

/// Emits the Python package for `ir`. When `only` is set, module files outside
/// it are skipped: their output is reused from the per-file cache. Names,
/// symbols and paths are still computed from the whole IR, so a partially
/// generated target is byte-identical to a clean build.
fn generate_python_project(
    ir: &SemanticIr,
    only: Option<&BTreeSet<String>>,
) -> Result<Vec<GeneratedFile>, PluginError> {
    let mut renamed = ir.clone();
    universal_core::rename_identifiers(&mut renamed, &python_safe_name);
    let ir = &renamed;
    let mut names = declaration_names(ir);
    // Source-language semantics that the IR operator alone cannot express,
    // such as JavaScript's IEEE division by zero.
    names.insert(
        "@source-language".to_string(),
        ir.metadata.source_language.clone(),
    );
    let symbols = module_symbols(ir);
    let mut paths = BTreeMap::new();
    for module in &ir.modules {
        let path = module_relative_path(&module.name, "py")?;
        if paths.values().any(|existing| existing == &path) {
            return Err(PluginError::Unsupported(format!(
                "two TypeScript sources map to the same Python module path `{path}`"
            )));
        }
        paths.insert(module.name.clone(), path);
    }
    let mut files = Vec::new();
    let mut packages = std::collections::BTreeSet::new();
    // The role directory is itself a package so relative imports resolve.
    packages.insert("__init__.py".to_string());
    for path in paths.values() {
        let components = path.split('/').collect::<Vec<_>>();
        for depth in 1..components.len() {
            packages.insert(format!("{}/__init__.py", components[..depth].join("/")));
        }
    }
    for package in packages {
        files.push(GeneratedFile {
            relative_path: format!("backend/{package}"),
            contents: String::new(),
        });
    }
    for module in &ir.modules {
        if only.is_some_and(|only| !only.contains(&module.name)) {
            continue;
        }
        let path = paths.get(&module.name).expect("module path is registered");
        let mut lines = vec![
            "from __future__ import annotations".to_string(),
            String::new(),
            "from dataclasses import dataclass".to_string(),
            "from enum import Enum, auto".to_string(),
        ];
        if module
            .declarations
            .iter()
            .any(|declaration| matches!(declaration.kind, DeclarationKind::Interface(_)))
        {
            lines.push("from typing import Protocol".to_string());
        }
        let mut references = std::collections::BTreeSet::new();
        for declaration in &module.declarations {
            collect_declaration_references(declaration, &mut references);
        }
        let local_names = module
            .declarations
            .iter()
            .map(|declaration| declaration.name.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        let mut imports = std::collections::BTreeSet::new();
        let mut imported_from = BTreeMap::<String, String>::new();
        for reference in references {
            let Some((owner, name)) = symbols.get(&reference) else {
                continue;
            };
            if owner == &module.name {
                continue;
            }
            if local_names.contains(name.as_str()) {
                return Err(PluginError::Unsupported(format!(
                    "imported name `{name}` collides with a declaration in `{}`",
                    module.name
                )));
            }
            if let Some(existing) = imported_from.insert(name.clone(), owner.clone()) {
                if &existing != owner {
                    return Err(PluginError::Unsupported(format!(
                        "name `{name}` is imported from both `{existing}` and `{owner}`"
                    )));
                }
            }
            let target = paths.get(owner).ok_or_else(|| {
                PluginError::InvalidInput(format!("missing Python path for `{owner}`"))
            })?;
            imports.insert(format!(
                "{} import {name}",
                python_import_statement(path, target)
            ));
        }
        if !imports.is_empty() {
            lines.extend(imports);
        }
        lines.push(String::new());
        let mut declarations = module.declarations.iter().collect::<Vec<_>>();
        declarations.sort_by(|left, right| left.name.cmp(&right.name));
        order_python_declarations(&mut declarations, &names)?;
        let mut emitted = std::collections::BTreeSet::new();
        for declaration in declarations {
            if !emitted.insert(declaration.name.clone()) {
                return Err(PluginError::Unsupported(format!(
                    "duplicate declaration name `{}` in `{}`",
                    declaration.name, module.name
                )));
            }
            lines.push(String::new());
            emit_python_declaration(declaration, &names, &mut lines)?;
        }
        let mut contents = format!("{}\n", lines.join("\n"));
        if contents.contains("_UniversalThrown(") {
            contents.push_str(
                "\n\nclass _UniversalThrown(Exception):\n    def __init__(self, value):\n        super().__init__(value)\n        self.universal_value = value\n",
            );
        }
        if contents.contains("_universal_rem(") {
            if module
                .declarations
                .iter()
                .any(|declaration| declaration.name == "_universal_rem")
            {
                return Err(PluginError::Unsupported(format!(
                    "module `{}` declares `_universal_rem`, which the truncating-remainder helper needs",
                    module.name
                )));
            }
            contents.push_str(
                "\n\ndef _universal_rem(a, b):\n    \"\"\"Truncating remainder (JavaScript/Go `%`), operands evaluated once.\"\"\"\n    if b == 0:\n        if isinstance(a, int) and isinstance(b, int):\n            raise ZeroDivisionError(\"integer modulo by zero\")\n        return float(\"nan\")\n    r = a % b\n    if r != 0 and (r < 0) != (a < 0):\n        r -= b\n    return r\n",
            );
        }
        if contents.contains("_universal_div(") {
            if module
                .declarations
                .iter()
                .any(|declaration| declaration.name == "_universal_div")
            {
                return Err(PluginError::Unsupported(format!(
                    "module `{}` declares `_universal_div`, which the IEEE division helper needs",
                    module.name
                )));
            }
            contents.push_str(
                "\n\ndef _universal_div(a, b):\n    \"\"\"JavaScript division: IEEE-754 results, so a zero divisor is infinity, not an error.\"\"\"\n    import math\n\n    if b == 0:\n        if a != a or a == 0:\n            return float(\"nan\")\n        sign = math.copysign(1.0, float(a)) * math.copysign(1.0, float(b))\n        return math.copysign(float(\"inf\"), sign)\n    return a / b\n",
            );
        }
        files.push(GeneratedFile {
            relative_path: format!("backend/{path}"),
            contents,
        });
    }
    validate_generated_files(&files)?;
    Ok(files)
}

/// Deterministic Cargo package name derived from the project name.
///
/// Non-alphanumeric characters become `-`, separators are collapsed, the result
/// is lowercased, and an empty or digit-leading name is made valid. The same
/// project name always yields the same package name.
fn cargo_package_name(project_name: &str) -> String {
    let mut name = String::new();
    for character in project_name.chars() {
        if character.is_ascii_alphanumeric() {
            name.push(character.to_ascii_lowercase());
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    let name = name.trim_matches('-').to_string();
    let name = if name.is_empty() {
        "universal-module".to_string()
    } else {
        name
    };
    if name
        .chars()
        .next()
        .is_some_and(|character| character.is_ascii_digit())
    {
        format!("m-{name}")
    } else {
        name
    }
}

fn rust_module_identifier(source_id: &str) -> Result<String, PluginError> {
    let path = module_relative_path(source_id, "rs")?;
    let stem = path.strip_suffix(".rs").unwrap_or(&path);
    let mut identifier = String::new();
    for part in stem.split('/') {
        if !identifier.is_empty() {
            identifier.push('_');
        }
        for character in part.chars() {
            if character.is_ascii_alphanumeric() {
                identifier.push(character.to_ascii_lowercase());
            } else {
                identifier.push('_');
            }
        }
    }
    if identifier.is_empty() {
        return Err(PluginError::InvalidInput(format!(
            "source path cannot be a Rust module name: {source_id}"
        )));
    }
    if identifier
        .chars()
        .next()
        .is_some_and(|character| character.is_ascii_digit())
    {
        identifier.insert_str(0, "m_");
    }
    Ok(identifier)
}

fn emit_rust_declaration(
    declaration: &Declaration,
    names: &BTreeMap<String, String>,
    interfaces: &BTreeMap<String, &universal_core::InterfaceDeclaration>,
    lines: &mut Vec<String>,
) -> Result<(), PluginError> {
    match &declaration.kind {
        DeclarationKind::Type(ty) => match &ty.definition {
            TypeDefinition::Struct { fields } => {
                lines.push("#[derive(Debug, Clone, PartialEq)]".to_string());
                lines.push(format!("pub struct {} {{", declaration.name));
                for field in fields {
                    let ty = rust_type(&field.ty, names).ok_or_else(|| {
                        PluginError::Unsupported(format!(
                            "no Rust type mapping for {}.{}",
                            declaration.name, field.name
                        ))
                    })?;
                    if field.optional {
                        lines.push(format!("    pub {}: Option<{}>,", field.name, ty));
                    } else {
                        lines.push(format!("    pub {}: {},", field.name, ty));
                    }
                }
                lines.push("}".to_string());
            }
            TypeDefinition::Alias { target } => {
                let ty = rust_type(target, names).ok_or_else(|| {
                    PluginError::Unsupported(format!(
                        "no Rust type mapping for alias `{}`",
                        declaration.name
                    ))
                })?;
                lines.push(format!("pub type {} = {};", declaration.name, ty));
            }
            TypeDefinition::Enum { variants } => {
                lines.push("#[derive(Debug, Clone, Copy, PartialEq, Eq)]".to_string());
                lines.push(format!("pub enum {} {{", declaration.name));
                for variant in variants {
                    if !variant.fields.is_empty() {
                        return Err(PluginError::Unsupported(format!(
                            "enum variant `{}::{}` carries fields that the Rust backend cannot emit",
                            declaration.name, variant.name
                        )));
                    }
                    lines.push(format!("    {},", variant.name));
                }
                lines.push("}".to_string());
            }
        },
        DeclarationKind::Function(function) => {
            // Synthetic `__some` constructor marker from the Rust frontend:
            // recognized inline by the backends, never emitted as a function.
            if declaration.name != "__some" {
                lines.push(rust_function(declaration, function, names)?);
            }
        }
        DeclarationKind::Class(class) => {
            lines.extend(rust_class(declaration, class, names, interfaces)?);
        }
        DeclarationKind::Interface(interface) => {
            lines.extend(rust_trait(declaration, interface, names)?);
        }
        DeclarationKind::Variable(variable) => {
            let ty = rust_type(&variable.ty, names).ok_or_else(|| {
                PluginError::Unsupported(format!(
                    "no Rust type mapping for module constant `{}`",
                    declaration.name
                ))
            })?;
            let Some(initializer) = &variable.initializer else {
                return Err(PluginError::Unsupported(format!(
                    "Rust backend cannot emit an uninitialized module constant `{}`",
                    declaration.name
                )));
            };
            if !matches!(initializer.kind, ExpressionKind::Literal { .. }) {
                return Err(PluginError::Unsupported(format!(
                    "Rust backend can only emit module constants initialized with literals (`{}`)",
                    declaration.name
                )));
            }
            let value = rust_expression(initializer, names).ok_or_else(|| {
                PluginError::Unsupported(format!(
                    "no Rust expression mapping for module constant `{}`",
                    declaration.name
                ))
            })?;
            lines.push(format!(
                "pub static {}: {} = {};",
                declaration.name, ty, value
            ));
        }
    }
    Ok(())
}

fn generate_rust_project(
    ir: &SemanticIr,
    only: Option<&BTreeSet<String>>,
) -> Result<Vec<GeneratedFile>, PluginError> {
    let mut renamed = ir.clone();
    universal_core::rename_identifiers(&mut renamed, &rust_safe_name);
    let ir = &renamed;
    let mut names = declaration_names(ir);
    // Source-language semantics that the IR operator alone cannot express
    // (kept in the existing name map, like the boolean markers).
    names.insert(
        "@source-language".to_string(),
        ir.metadata.source_language.clone(),
    );
    // Interface declarations by ID, for generic-trait instantiation inference.
    let interfaces = ir
        .modules
        .iter()
        .flat_map(|module| module.declarations.iter())
        .filter_map(|declaration| match &declaration.kind {
            DeclarationKind::Interface(interface) => {
                Some((declaration.id.clone(), interface.as_ref()))
            }
            _ => None,
        })
        .collect::<BTreeMap<_, _>>();
    let symbols = module_symbols(ir);
    let mut module_names = BTreeMap::new();
    for module in &ir.modules {
        let name = rust_module_identifier(&module.name)?;
        if module_names.values().any(|existing| existing == &name) {
            return Err(PluginError::Unsupported(format!(
                "two TypeScript sources map to the same Rust module name `{name}`"
            )));
        }
        module_names.insert(module.name.clone(), name);
    }

    let mut root = Vec::new();
    let mut files = Vec::new();
    for module in &ir.modules {
        let module_name = module_names
            .get(&module.name)
            .expect("module name is registered");
        let module_path = module_relative_path(&module.name, "rs")?;
        root.push(format!("#[path = \"{module_path}\"]"));
        root.push(format!("pub mod {module_name};"));
        root.push(String::new());
        // The module root above always covers every module; only the module
        // file itself may be reused from the per-file cache.
        if only.is_some_and(|only| !only.contains(&module.name)) {
            continue;
        }

        let mut lines = Vec::new();
        let mut references = std::collections::BTreeSet::new();
        for declaration in &module.declarations {
            collect_declaration_references(declaration, &mut references);
        }
        let local_names = module
            .declarations
            .iter()
            .map(|declaration| declaration.name.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        let mut imports = std::collections::BTreeSet::new();
        let mut imported_from = BTreeMap::<String, String>::new();
        for reference in references {
            let Some((owner, name)) = symbols.get(&reference) else {
                continue;
            };
            if owner == &module.name {
                continue;
            }
            if local_names.contains(name.as_str()) {
                return Err(PluginError::Unsupported(format!(
                    "imported name `{name}` collides with a declaration in `{}`",
                    module.name
                )));
            }
            if let Some(existing) = imported_from.insert(name.clone(), owner.clone()) {
                if &existing != owner {
                    return Err(PluginError::Unsupported(format!(
                        "name `{name}` is imported from both `{existing}` and `{owner}`"
                    )));
                }
            }
            let owner_module = module_names.get(owner).ok_or_else(|| {
                PluginError::InvalidInput(format!("missing Rust module for `{owner}`"))
            })?;
            imports.insert(format!("use crate::{owner_module}::{name};"));
        }
        if !imports.is_empty() {
            lines.extend(imports);
            lines.push(String::new());
        }
        let mut declarations = module.declarations.iter().collect::<Vec<_>>();
        declarations.sort_by(|left, right| left.name.cmp(&right.name));
        let mut emitted = std::collections::BTreeSet::new();
        for declaration in declarations {
            if !emitted.insert(declaration.name.clone()) {
                return Err(PluginError::Unsupported(format!(
                    "duplicate declaration name `{}` in `{}`",
                    declaration.name, module.name
                )));
            }
            emit_rust_declaration(declaration, &names, &interfaces, &mut lines)?;
            lines.push(String::new());
        }
        let mut contents = lines.join("\n");
        if contents.contains("numeric::") {
            // Private per-module adapter keeps every generated file self-contained.
            contents.push_str("\n#[allow(dead_code)]\nmod numeric {\n");
            for line in NUMERIC_RUNTIME
                .lines()
                .filter(|line| !line.starts_with("//!"))
            {
                contents.push_str(&format!("    {line}\n").replace("    \n", "\n"));
            }
            contents.push_str("}\n");
        }
        files.push(GeneratedFile {
            relative_path: format!("backend/{module_path}"),
            contents,
        });
    }
    files.insert(
        0,
        GeneratedFile {
            relative_path: "backend/lib.rs".to_string(),
            contents: root.join("\n"),
        },
    );
    validate_generated_files(&files)?;
    Ok(files)
}

/// Small, deterministic arithmetic adapter emitted next to generated Rust modules.
const NUMERIC_RUNTIME: &str = "\
//! Generated by UNIVERSAL. Integer arithmetic fails loudly on overflow instead of
//! wrapping, because the source language's integers are not fixed width.

pub(super) trait Number: Copy {
    fn add(self, other: Self) -> Self;
    fn sub(self, other: Self) -> Self;
    fn mul(self, other: Self) -> Self;
    fn div_floor(self, other: Self) -> Self;
    fn rem(self, other: Self) -> Self;
    fn rem_trunc(self, other: Self) -> Self;
}

impl Number for i64 {
    fn add(self, other: Self) -> Self {
        self.checked_add(other).expect(\"integer overflow in addition\")
    }
    fn sub(self, other: Self) -> Self {
        self.checked_sub(other).expect(\"integer overflow in subtraction\")
    }
    fn mul(self, other: Self) -> Self {
        self.checked_mul(other).expect(\"integer overflow in multiplication\")
    }
    fn div_floor(self, other: Self) -> Self {
        assert!(other != 0, \"integer division by zero\");
        let q = self.checked_div(other).expect(\"integer overflow in division\");
        let r = self.wrapping_rem(other);
        if r != 0 && (r < 0) != (other < 0) { q - 1 } else { q }
    }
    fn rem(self, other: Self) -> Self {
        assert!(other != 0, \"integer modulo by zero\");
        let r = self.wrapping_rem(other);
        if r != 0 && (r < 0) != (other < 0) { r + other } else { r }
    }
    fn rem_trunc(self, other: Self) -> Self {
        assert!(other != 0, \"integer modulo by zero\");
        self.wrapping_rem(other)
    }
}

impl Number for f64 {
    fn add(self, other: Self) -> Self {
        self + other
    }
    fn sub(self, other: Self) -> Self {
        self - other
    }
    fn mul(self, other: Self) -> Self {
        self * other
    }
    fn div_floor(self, other: Self) -> Self {
        assert!(other != 0.0, \"float division by zero\");
        (self / other).floor()
    }
    fn rem(self, other: Self) -> Self {
        let r = self % other;
        if r != 0.0 && (r < 0.0) != (other < 0.0) { r + other } else { r }
    }
    fn rem_trunc(self, other: Self) -> Self {
        self % other
    }
}

pub(super) fn add<T: Number>(left: T, right: T) -> T {
    left.add(right)
}

pub(super) fn sub<T: Number>(left: T, right: T) -> T {
    left.sub(right)
}

pub(super) fn mul<T: Number>(left: T, right: T) -> T {
    left.mul(right)
}

pub(super) fn div_floor<T: Number>(left: T, right: T) -> T {
    left.div_floor(right)
}

pub(super) fn rem<T: Number>(left: T, right: T) -> T {
    left.rem(right)
}

pub(super) fn rem_trunc<T: Number>(left: T, right: T) -> T {
    left.rem_trunc(right)
}

/// Python integer division always produces a float and raises on a zero
/// divisor; Rust float division would silently return infinity.
pub(super) fn div_int(left: i64, right: i64) -> f64 {
    assert!(right != 0, \"integer division or modulo by zero\");
    left as f64 / right as f64
}

/// Python float division raises on a zero divisor; Rust returns infinity.
pub(super) fn div_float(left: f64, right: f64) -> f64 {
    assert!(right != 0.0, \"float division by zero\");
    left / right
}
";

fn validate_external_frontend_ir(
    ir: &SemanticIr,
    sources: &[(String, Vec<u8>)],
) -> Result<(), ApplicationError> {
    let validation = ir.validate();
    if !validation.is_valid() {
        let messages = validation
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(ApplicationError::Unsupported(format!(
            "plugin frontend produced invalid semantic IR: {messages}"
        )));
    }
    let source_ids = sources
        .iter()
        .map(|(path, _)| path.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    for module in &ir.modules {
        if !source_ids.contains(module.name.as_str()) {
            return Err(ApplicationError::Unsupported(format!(
                "plugin frontend IR module `{}` does not correspond to an input source file",
                module.name
            )));
        }
        if !source_ids.contains(module.span.source_id.as_str()) {
            return Err(ApplicationError::Unsupported(format!(
                "plugin frontend IR span references unknown source `{}`",
                module.span.source_id
            )));
        }
    }
    let declarations: usize = ir
        .modules
        .iter()
        .map(|module| module.declarations.len())
        .sum();
    if declarations == 0 {
        return Err(ApplicationError::Unsupported(
            "frontend produced no declarations from the selected sources".to_string(),
        ));
    }
    Ok(())
}

const PROJECT_INVENTORY_SCHEMA_VERSION: u32 = 1;
const MAX_ENVIRONMENT_REFERENCES: usize = 10_000;

/// How a file in the source project can move to the target project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FileDisposition {
    /// Source code that the conversion pipeline can lower.
    ConvertibleSource,
    /// A resource that can be copied verbatim by the user.
    CopyableResource,
    /// Configuration that has a target equivalent but needs rewriting.
    MappableConfiguration,
    /// Something a human must migrate (secrets, docs, scripts, ...).
    ManualMigration,
    /// No supported migration path.
    Unsupported,
}

impl FileDisposition {
    fn id(self) -> &'static str {
        match self {
            Self::ConvertibleSource => "convertible-source",
            Self::CopyableResource => "copyable-resource",
            Self::MappableConfiguration => "mappable-configuration",
            Self::ManualMigration => "manual-migration",
            Self::Unsupported => "unsupported",
        }
    }
}

/// One classified source-project file. `handled` describes what this
/// conversion actually did, not what a migration could do later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectFileClassification {
    pub path: String,
    pub kind: String,
    pub disposition: FileDisposition,
    pub handled: bool,
    pub reason: String,
}

/// A module in the converted project and the project modules it references.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModuleGraphNode {
    pub module: String,
    pub declarations: usize,
    pub imports: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EntryPoint {
    pub path: String,
    pub kind: String,
    pub evidence: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnvironmentReference {
    pub name: String,
    pub path: String,
    pub line: usize,
    pub pattern: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedDependency {
    pub ecosystem: String,
    pub name: String,
    pub requirement: Option<String>,
    pub resolved_version: Option<String>,
    pub dependency_kind: String,
    pub checksum: Option<String>,
}

/// Dependency graph summary. `details` keeps the full manifest inventory
/// (path/workspace sources, platform markers, unsupported shapes, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DependencyGraphInventory {
    pub direct_dependencies: Vec<String>,
    pub workspace_members: Vec<String>,
    pub manifests: Vec<String>,
    pub local_edges: Vec<ProjectDependencyEdge>,
    pub cycles: Vec<Vec<String>>,
    pub resolved: Vec<ResolvedDependency>,
    pub unsupported: Vec<String>,
    pub details: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectConversionInventory {
    pub schema_version: u32,
    pub project_kind: String,
    pub nested_project_boundaries: Vec<String>,
    pub workspace_manifests: Vec<String>,
    pub workspace_members: Vec<String>,
    pub module_graph: Vec<ModuleGraphNode>,
    pub entry_points: Vec<EntryPoint>,
    pub dependency_graph: DependencyGraphInventory,
    pub application_roles: Vec<String>,
    pub files: Vec<ProjectFileClassification>,
    pub assets_and_resources: Vec<String>,
    pub configuration_files: Vec<String>,
    pub environment_references: Vec<EnvironmentReference>,
    pub test_files: Vec<String>,
    pub build_and_packaging_files: Vec<String>,
    pub framework_architecture: Vec<String>,
    pub external_api_contracts: Vec<String>,
    pub counts: BTreeMap<String, usize>,
    /// What the conversion actually did.
    pub handled: Vec<String>,
    /// Explicit non-claims: things this conversion did NOT do.
    pub not_handled: Vec<String>,
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn file_extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| format!(".{}", extension.to_ascii_lowercase()))
        .unwrap_or_default()
}

fn is_test_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = file_name(&lower);
    lower.starts_with("tests/")
        || lower.contains("/tests/")
        || lower.starts_with("test/")
        || lower.contains("/test/")
        || lower.contains("__tests__/")
        || name.starts_with("test_")
        || name.ends_with("_test.go")
        || name.contains(".test.")
        || name.contains(".spec.")
}

fn is_secret_file(lower: &str) -> bool {
    lower == ".env"
        || (lower.starts_with(".env.")
            && !matches!(lower, ".env.example" | ".env.sample" | ".env.template"))
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || lower.ends_with(".p12")
        || lower.ends_with(".pfx")
        || lower.ends_with(".jks")
        || lower.starts_with("id_rsa")
        || lower.starts_with("id_ed25519")
        || lower == "credentials.json"
        || lower.starts_with("secrets.")
        || lower.starts_with("service-account")
}

fn is_lockfile(lower: &str) -> bool {
    matches!(
        lower,
        "package-lock.json"
            | "npm-shrinkwrap.json"
            | "yarn.lock"
            | "pnpm-lock.yaml"
            | "bun.lock"
            | "bun.lockb"
            | "cargo.lock"
            | "poetry.lock"
            | "uv.lock"
            | "pipfile.lock"
            | "pubspec.lock"
            | "go.sum"
            | "gradle.lockfile"
            | "packages.lock.json"
            | "package.resolved"
            | "composer.lock"
            | "gemfile.lock"
            | "mix.lock"
    )
}

fn is_configuration_file(lower: &str) -> bool {
    matches!(
        lower,
        "package.json"
            | "pyproject.toml"
            | "cargo.toml"
            | "go.mod"
            | "pom.xml"
            | "pubspec.yaml"
            | "package.swift"
            | "cmakelists.txt"
            | "meson.build"
            | "makefile"
            | "justfile"
            | "jenkinsfile"
            | "dockerfile"
            | ".editorconfig"
            | ".npmrc"
            | ".nvmrc"
            | ".python-version"
            | "bunfig.toml"
            | "rust-toolchain.toml"
            | "mypy.ini"
            | "pytest.ini"
            | "tox.ini"
            | "ruff.toml"
            | "setup.cfg"
            | "setup.py"
            | "manifest.in"
            | ".gitlab-ci.yml"
    ) || lower.starts_with("tsconfig")
        || lower.starts_with("dockerfile")
        || lower.starts_with("docker-compose")
        || lower.starts_with("build.gradle")
        || lower.starts_with("settings.gradle")
        || lower.starts_with(".eslintrc")
        || lower.starts_with("eslint.config.")
        || lower.starts_with(".prettierrc")
        || lower.starts_with("prettier.config.")
        || lower.starts_with("jest.config.")
        || lower.starts_with("vite.config.")
        || lower.starts_with("webpack.config.")
        || lower.starts_with("rollup.config.")
        || lower.starts_with("gradlew")
        || lower.starts_with("mvnw")
        || lower.starts_with("taskfile")
        || lower.starts_with(".env.example")
        || lower.starts_with(".env.sample")
        || lower.starts_with(".env.template")
}

fn is_contract_file(lower: &str) -> bool {
    lower.starts_with("openapi.")
        || lower.starts_with("swagger.")
        || lower.starts_with("asyncapi.")
        || lower.starts_with("api-schema.")
        || matches!(
            file_extension(lower).as_str(),
            ".proto" | ".graphql" | ".gql" | ".raml" | ".wadl"
        )
}

fn is_documentation_file(lower: &str) -> bool {
    lower.starts_with("readme")
        || lower.starts_with("license")
        || lower.starts_with("changelog")
        || lower.starts_with("contributing")
        || matches!(file_extension(lower).as_str(), ".md" | ".rst" | ".adoc")
}

fn is_asset_extension(extension: &str) -> bool {
    matches!(
        extension,
        ".png"
            | ".jpg"
            | ".jpeg"
            | ".gif"
            | ".svg"
            | ".webp"
            | ".ico"
            | ".bmp"
            | ".tiff"
            | ".woff"
            | ".woff2"
            | ".ttf"
            | ".otf"
            | ".eot"
            | ".mp3"
            | ".mp4"
            | ".wav"
            | ".ogg"
            | ".pdf"
            | ".css"
            | ".scss"
            | ".less"
    )
}

fn is_binary_extension(extension: &str) -> bool {
    matches!(
        extension,
        ".exe"
            | ".dll"
            | ".so"
            | ".dylib"
            | ".class"
            | ".jar"
            | ".war"
            | ".bin"
            | ".o"
            | ".a"
            | ".lib"
            | ".pdb"
            | ".wasm"
            | ".zip"
            | ".tar"
            | ".gz"
            | ".7z"
            | ".pyc"
    )
}

fn is_known_source_extension(extension: &str) -> bool {
    matches!(
        extension,
        ".ts"
            | ".tsx"
            | ".js"
            | ".jsx"
            | ".mjs"
            | ".cjs"
            | ".py"
            | ".go"
            | ".rs"
            | ".java"
            | ".kt"
            | ".kts"
            | ".cs"
            | ".fs"
            | ".vb"
            | ".swift"
            | ".c"
            | ".h"
            | ".cc"
            | ".cpp"
            | ".cxx"
            | ".hpp"
            | ".dart"
            | ".rb"
            | ".php"
            | ".scala"
            | ".m"
            | ".mm"
            | ".lua"
            | ".r"
            | ".html"
            | ".vue"
            | ".svelte"
    )
}

fn classify_project_file(
    path: &str,
    convertible_modules: &BTreeSet<String>,
    convertible_extensions: &BTreeSet<String>,
) -> ProjectFileClassification {
    let lower = file_name(path).to_ascii_lowercase();
    let extension = file_extension(path);
    let test = is_test_path(path);
    let (kind, disposition, handled, reason) = if is_secret_file(&lower) {
        (
            "secret".to_string(),
            FileDisposition::ManualMigration,
            false,
            "contents are never read or copied; migrate it through your secret manager".to_string(),
        )
    } else if is_lockfile(&lower) {
        (
            "lockfile".to_string(),
            FileDisposition::Unsupported,
            false,
            "read for dependency inventory only; target lockfiles are regenerated by the target package manager".to_string(),
        )
    } else if is_configuration_file(&lower) {
        (
            "configuration".to_string(),
            FileDisposition::MappableConfiguration,
            false,
            "not rewritten; migrate the setting to the target build system".to_string(),
        )
    } else if is_contract_file(&lower) {
        (
            "api-contract".to_string(),
            FileDisposition::MappableConfiguration,
            false,
            "not regenerated; review the contract before re-implementing it".to_string(),
        )
    } else if is_documentation_file(&lower) {
        (
            "documentation".to_string(),
            FileDisposition::ManualMigration,
            false,
            "documentation is not rewritten".to_string(),
        )
    } else if convertible_extensions.contains(&extension) {
        if lower == "__init__.py" {
            (
                "package-marker".to_string(),
                FileDisposition::ConvertibleSource,
                true,
                "package structure is regenerated by the backend".to_string(),
            )
        } else if convertible_modules.contains(path) {
            (
                if test { "test-source" } else { "source" }.to_string(),
                FileDisposition::ConvertibleSource,
                true,
                "converted to the selected target backends".to_string(),
            )
        } else {
            (
                if test { "test-source" } else { "source" }.to_string(),
                FileDisposition::ConvertibleSource,
                false,
                "no IR module was produced for this source".to_string(),
            )
        }
    } else if is_asset_extension(&extension) {
        (
            "asset".to_string(),
            FileDisposition::CopyableResource,
            false,
            "not copied; add it to the target project manually".to_string(),
        )
    } else if is_binary_extension(&extension) {
        (
            "binary".to_string(),
            FileDisposition::Unsupported,
            false,
            "binary artifacts cannot be converted".to_string(),
        )
    } else if matches!(extension.as_str(), ".sh" | ".ps1" | ".bat" | ".cmd") {
        (
            "script".to_string(),
            FileDisposition::ManualMigration,
            false,
            "scripts are not translated".to_string(),
        )
    } else if extension == ".sql" {
        (
            "database-migration".to_string(),
            FileDisposition::ManualMigration,
            false,
            "database migrations are not translated".to_string(),
        )
    } else if is_known_source_extension(&extension) {
        (
            "foreign-source".to_string(),
            FileDisposition::Unsupported,
            false,
            "source language is not supported by this conversion".to_string(),
        )
    } else {
        (
            "unknown".to_string(),
            FileDisposition::Unsupported,
            false,
            "no converter for this file type; migration is manual".to_string(),
        )
    };
    ProjectFileClassification {
        path: path.to_string(),
        kind,
        disposition,
        handled,
        reason,
    }
}

fn module_graph(ir: &SemanticIr) -> Vec<ModuleGraphNode> {
    let symbols = module_symbols(ir);
    let mut nodes = ir
        .modules
        .iter()
        .map(|module| {
            let mut references = std::collections::BTreeSet::new();
            for declaration in &module.declarations {
                collect_declaration_references(declaration, &mut references);
            }
            let imports = references
                .iter()
                .filter_map(|reference| symbols.get(reference))
                .filter(|(owner, _)| owner != &module.name)
                .map(|(owner, _)| owner.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect();
            ModuleGraphNode {
                module: module.name.clone(),
                declarations: module.declarations.len(),
                imports,
            }
        })
        .collect::<Vec<_>>();
    nodes.sort_by(|left, right| left.module.cmp(&right.module));
    nodes
}

fn entry_points(files: &[String]) -> Vec<EntryPoint> {
    const CONVENTIONAL: &[(&str, &str)] = &[
        ("main.ts", "application"),
        ("index.ts", "library"),
        ("app.ts", "application"),
        ("server.ts", "server"),
        ("main.py", "application"),
        ("app.py", "application"),
        ("manage.py", "server"),
        ("__main__.py", "application"),
        ("main.go", "application"),
        ("main.rs", "application"),
        ("lib.rs", "library"),
        ("main.dart", "application"),
        ("program.cs", "application"),
        ("main.cpp", "application"),
        ("main.java", "application"),
        ("cli.ts", "cli"),
        ("cli.py", "cli"),
    ];
    let mut entries = Vec::new();
    for path in files {
        let lower = file_name(path).to_ascii_lowercase();
        for (candidate, kind) in CONVENTIONAL {
            if lower == *candidate {
                entries.push(EntryPoint {
                    path: path.clone(),
                    kind: kind.to_string(),
                    evidence: format!("conventional entry file name `{candidate}`"),
                });
                break;
            }
        }
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    entries.dedup_by(|left, right| left.path == right.path);
    entries
}

fn application_roles(
    analysis: &universal_core::ProjectAnalysis,
    entries: &[EntryPoint],
    test_files: &[String],
) -> Vec<String> {
    let mut roles = BTreeSet::new();
    for framework in &analysis.frameworks {
        match framework.name.as_str() {
            "React" | "Next.js" | "Vue" | "Nuxt" | "Svelte" | "SvelteKit" | "Angular" | "Astro"
            | "Flutter" => {
                roles.insert("web-frontend".to_string());
            }
            "Express" | "Fastify" | "NestJS" => {
                roles.insert("backend-service".to_string());
            }
            _ => {}
        }
    }
    if analysis
        .frameworks
        .iter()
        .any(|framework| framework.name.contains("Spring") || framework.name == "Django")
    {
        roles.insert("backend-service".to_string());
    }
    for entry in entries {
        match entry.kind.as_str() {
            "server" => {
                roles.insert("server".to_string());
            }
            "cli" => {
                roles.insert("cli".to_string());
            }
            "application" => {
                roles.insert("application".to_string());
            }
            "library" => {
                roles.insert("library".to_string());
            }
            _ => {}
        }
    }
    if entries.is_empty() {
        roles.insert("library".to_string());
    }
    if !test_files.is_empty() {
        roles.insert("test-suite".to_string());
    }
    roles.into_iter().collect()
}

fn framework_architecture(
    analysis: &universal_core::ProjectAnalysis,
    files: &[String],
) -> Vec<String> {
    let mut architecture = analysis
        .frameworks
        .iter()
        .map(|framework| framework.name.clone())
        .collect::<BTreeSet<_>>();
    let has = |prefix: &str| files.iter().any(|path| path.starts_with(prefix));
    if architecture.contains("Next.js") {
        if files
            .iter()
            .any(|path| path.starts_with("app/") && file_name(path).starts_with("page."))
        {
            architecture.insert("next-app-router".to_string());
        }
        if has("pages/") {
            architecture.insert("next-pages-router".to_string());
        }
    }
    if files.iter().any(|path| file_name(path) == "manage.py") {
        architecture.insert("django-project-layout".to_string());
    }
    if has("src/main/java/") {
        architecture.insert("jvm-standard-layout".to_string());
    }
    if has("cmd/") {
        architecture.insert("go-cmd-layout".to_string());
    }
    if has("internal/") {
        architecture.insert("go-internal-packages".to_string());
    }
    if files
        .iter()
        .any(|path| path.ends_with("prisma/schema.prisma"))
    {
        architecture.insert("prisma-data-layer".to_string());
    }
    if files.iter().any(|path| path.starts_with("db/migrate/")) {
        architecture.insert("rails-migrations".to_string());
    }
    architecture.into_iter().collect()
}

fn environment_names(line: &str) -> Vec<(String, String)> {
    let mut names = Vec::new();
    for (needle, pattern) in [
        ("process.env.", "process.env"),
        ("import.meta.env.", "import.meta.env"),
        ("os.environ[", "os.environ"),
        ("os.environ.get(", "os.environ.get"),
        ("os.getenv(", "os.getenv"),
        ("os.Getenv(", "os.Getenv"),
        ("Deno.env.get(", "Deno.env.get"),
    ] {
        let mut rest = line;
        while let Some(index) = rest.find(needle) {
            let after = &rest[index + needle.len()..];
            let name = match after.chars().next() {
                Some(quote @ ('"' | '\'')) => {
                    after[1..].split(quote).next().unwrap_or("").to_string()
                }
                _ => after
                    .chars()
                    .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
                    .collect::<String>(),
            };
            if !name.is_empty() {
                names.push((name, pattern.to_string()));
            }
            rest = after;
        }
    }
    names
}

fn scan_environment_references(
    sources: &[(String, Vec<u8>)],
    references: &mut Vec<EnvironmentReference>,
) {
    for (path, contents) in sources {
        if is_binary_extension(&file_extension(path)) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(contents) else {
            continue;
        };
        for (index, line) in text.lines().enumerate() {
            for (name, pattern) in environment_names(line) {
                if references.len() >= MAX_ENVIRONMENT_REFERENCES {
                    return;
                }
                references.push(EnvironmentReference {
                    name,
                    path: path.clone(),
                    line: index + 1,
                    pattern,
                });
            }
        }
    }
}

fn build_project_inventory(
    root: &Path,
    ir: &SemanticIr,
    source_contents: &[(String, Vec<u8>)],
) -> Result<ProjectConversionInventory, ApplicationError> {
    let files = universal_project::list_project_files(root)?;
    let analysis = universal_project::analyze_project(root)?;
    let manifest_inventory = universal_project::analyze_manifest_inventory(root)?;

    let convertible_modules = ir
        .modules
        .iter()
        .map(|module| module.name.clone())
        .collect::<BTreeSet<_>>();
    let convertible_extensions = ir
        .modules
        .iter()
        .map(|module| file_extension(&module.name))
        .filter(|extension| !extension.is_empty())
        .collect::<BTreeSet<_>>();

    let mut classifications = files
        .iter()
        .map(|path| classify_project_file(path, &convertible_modules, &convertible_extensions))
        .collect::<Vec<_>>();
    classifications.sort_by(|left, right| left.path.cmp(&right.path));

    let assets_and_resources = classifications
        .iter()
        .filter(|file| file.disposition == FileDisposition::CopyableResource)
        .map(|file| file.path.clone())
        .collect::<Vec<_>>();
    let configuration_files = classifications
        .iter()
        .filter(|file| {
            file.disposition == FileDisposition::MappableConfiguration
                && file.kind == "configuration"
        })
        .map(|file| file.path.clone())
        .collect::<Vec<_>>();
    let test_files = classifications
        .iter()
        .filter(|file| file.kind == "test-source")
        .map(|file| file.path.clone())
        .collect::<Vec<_>>();
    let external_api_contracts = classifications
        .iter()
        .filter(|file| file.kind == "api-contract")
        .map(|file| file.path.clone())
        .collect::<Vec<_>>();
    let build_and_packaging_files = files
        .iter()
        .filter(|path| {
            let lower = file_name(path).to_ascii_lowercase();
            is_configuration_file(&lower)
                || is_lockfile(&lower)
                || lower.starts_with("dockerfile")
                || lower.starts_with("docker-compose")
                || lower.starts_with("gradlew")
                || lower.starts_with("mvnw")
                || lower == "manifest.in"
        })
        .cloned()
        .collect::<Vec<_>>();

    let mut environment_references = Vec::new();
    scan_environment_references(source_contents, &mut environment_references);
    for path in &files {
        let lower = file_name(path).to_ascii_lowercase();
        if !matches!(
            lower.as_str(),
            ".env.example" | ".env.sample" | ".env.template"
        ) {
            continue;
        }
        let Ok(text) = fs::read_to_string(root.join(path)) else {
            continue;
        };
        for (index, line) in text.lines().enumerate() {
            let key = line.split('=').next().unwrap_or("").trim();
            if key.is_empty() || key.starts_with('#') {
                continue;
            }
            environment_references.push(EnvironmentReference {
                name: key.to_string(),
                path: path.clone(),
                line: index + 1,
                pattern: "env-file-key".to_string(),
            });
        }
    }
    environment_references.sort_by(|left, right| {
        (&left.path, left.line, &left.name).cmp(&(&right.path, right.line, &right.name))
    });
    environment_references.dedup();

    let entries = entry_points(&files);
    let modules = module_graph(ir);
    let roles = application_roles(&analysis, &entries, &test_files);
    let architecture = framework_architecture(&analysis, &files);

    let mut counts = BTreeMap::<String, usize>::new();
    for file in &classifications {
        *counts.entry(file.kind.clone()).or_insert(0) += 1;
        *counts.entry(file.disposition.id().to_string()).or_insert(0) += 1;
        if file.handled {
            *counts.entry("handled-files".to_string()).or_insert(0) += 1;
        }
    }
    *counts.entry("modules".to_string()).or_insert(0) += ir.modules.len();
    *counts.entry("declarations".to_string()).or_insert(0) += ir
        .modules
        .iter()
        .map(|module| module.declarations.len())
        .sum::<usize>();
    *counts.entry("dependencies".to_string()).or_insert(0) += manifest_inventory.dependencies.len();
    *counts
        .entry("environment-references".to_string())
        .or_insert(0) += environment_references.len();

    let resolved = manifest_inventory
        .dependencies
        .iter()
        .map(|dependency| ResolvedDependency {
            ecosystem: dependency.ecosystem.clone(),
            name: dependency.name.clone(),
            requirement: dependency.requirement.clone(),
            resolved_version: dependency.resolved_version.clone(),
            dependency_kind: dependency.dependency_kind.clone(),
            checksum: dependency.checksum.clone(),
        })
        .collect::<Vec<_>>();

    let mut handled = vec![
        format!(
            "converted {} source modules ({} declarations) to the selected target backends",
            ir.modules.len(),
            ir.modules
                .iter()
                .map(|module| module.declarations.len())
                .sum::<usize>()
        ),
        "regenerated the target package/module structure".to_string(),
    ];
    if classifications
        .iter()
        .any(|file| file.kind == "package-marker" && file.handled)
    {
        handled.push("regenerated Python package markers".to_string());
    }
    let mut not_handled = Vec::new();
    if !assets_and_resources.is_empty() {
        not_handled.push(format!(
            "{} asset/resource files were not copied",
            assets_and_resources.len()
        ));
    }
    if !configuration_files.is_empty() {
        not_handled.push(format!(
            "{} configuration files were not rewritten",
            configuration_files.len()
        ));
    }
    let secrets = classifications
        .iter()
        .filter(|file| file.kind == "secret")
        .count();
    if secrets > 0 {
        not_handled.push(format!(
            "{secrets} secret files were not read, copied or rotated"
        ));
    }
    if !external_api_contracts.is_empty() {
        not_handled.push(format!(
            "{} external API contracts were not regenerated",
            external_api_contracts.len()
        ));
    }
    not_handled.push(
        "runtime configuration and environment values were not migrated or validated".to_string(),
    );
    not_handled.push("test files were converted as source but no test was executed".to_string());
    not_handled.push("dependencies were not installed".to_string());
    not_handled.push("source lockfiles were not reused".to_string());
    let ecosystems = manifest_inventory
        .manifests
        .iter()
        .map(|record| record.ecosystem.clone())
        .collect::<BTreeSet<_>>();
    if ecosystems.len() > 1 {
        not_handled.push(format!(
            "{} manifest ecosystems were inventoried; only the selected source language was converted",
            ecosystems.len()
        ));
    }

    Ok(ProjectConversionInventory {
        schema_version: PROJECT_INVENTORY_SCHEMA_VERSION,
        project_kind: if analysis.workspace_manifests.is_empty() {
            "package".to_string()
        } else {
            "workspace".to_string()
        },
        nested_project_boundaries: analysis.candidate_projects.clone(),
        workspace_manifests: analysis.workspace_manifests.clone(),
        workspace_members: analysis.workspace_members.clone(),
        module_graph: modules,
        entry_points: entries,
        dependency_graph: DependencyGraphInventory {
            direct_dependencies: analysis.dependencies.clone(),
            workspace_members: analysis.workspace_members.clone(),
            manifests: manifest_inventory
                .manifests
                .iter()
                .map(|record| record.path.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            local_edges: manifest_inventory.local_edges.clone(),
            cycles: manifest_inventory.cycles.clone(),
            resolved,
            unsupported: manifest_inventory.unsupported.clone(),
            details: manifest_inventory.to_json(),
        },
        application_roles: roles,
        files: classifications,
        assets_and_resources,
        configuration_files,
        environment_references,
        test_files,
        build_and_packaging_files,
        framework_architecture: architecture,
        external_api_contracts,
        counts,
        handled,
        not_handled,
    })
}

/// Generates a target's files. `only` restricts per-module file emission to
/// the listed modules for the built-in Python and Rust targets; aggregate files
/// are always emitted and other backends always generate everything.
fn generate_module_files(
    target: &ModuleTarget,
    ir: &SemanticIr,
    external: Option<&dyn ExternalBackend>,
    only: Option<&BTreeSet<String>>,
) -> Result<Vec<GeneratedFile>, PluginError> {
    let validation = ir.validate();
    if !validation.is_valid() {
        return Err(PluginError::InvalidInput(
            "backend received structurally invalid semantic IR".to_string(),
        ));
    }
    match target {
        ModuleTarget::PythonDataclasses => generate_python_project(ir, only),
        ModuleTarget::RustModule => generate_rust_project(ir, only),
        ModuleTarget::GoModule => crate::go_backend::generate_go_project(ir),
        ModuleTarget::External(id) => {
            let backend = external.ok_or_else(|| {
                PluginError::Unsupported(format!(
                    "plugin backend `{id}` is not available in this process"
                ))
            })?;
            if backend.id() != id {
                return Err(PluginError::Unsupported(format!(
                    "requested plugin backend `{id}` but `{}` was provided",
                    backend.id()
                )));
            }
            let files = backend.generate(ir).map_err(PluginError::Failed)?;
            validate_generated_files(&files)?;
            Ok(files)
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModuleConversionResult {
    pub schema_version: u32,
    pub destination: String,
    pub source_fingerprint: String,
    pub config_fingerprint: String,
    pub output_fingerprint: String,
    pub target: String,
    pub files: Vec<String>,
    pub declaration_count: usize,
    pub ir_cache_status: String,
    pub output_cache_status: String,
    /// Per-file reuse decision, one `"<role>:<generated path>:<hit|miss|...>"` per file.
    pub output_cache_files: Vec<String>,
    pub build_status: String,
    pub test_status: String,
    pub dependency_resolver: Option<String>,
    pub dependency_mappings: Vec<DependencyMapping>,
    pub validator: Option<String>,
    pub validation_status: String,
    pub project_inventory: ProjectConversionInventory,
}

impl Serialize for ModuleConversionResult {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("ModuleConversionResult", 18)?;
        state.serialize_field("schema_version", &self.schema_version)?;
        state.serialize_field("destination", &self.destination)?;
        state.serialize_field("source_fingerprint", &self.source_fingerprint)?;
        state.serialize_field("config_fingerprint", &self.config_fingerprint)?;
        state.serialize_field("output_fingerprint", &self.output_fingerprint)?;
        state.serialize_field("target", &self.target)?;
        state.serialize_field("files", &self.files)?;
        state.serialize_field("declaration_count", &self.declaration_count)?;
        state.serialize_field("ir_cache_status", &self.ir_cache_status)?;
        state.serialize_field("output_cache_status", &self.output_cache_status)?;
        state.serialize_field("output_cache_files", &self.output_cache_files)?;
        state.serialize_field("build_status", &self.build_status)?;
        state.serialize_field("test_status", &self.test_status)?;
        state.serialize_field("dependency_resolver", &self.dependency_resolver)?;
        state.serialize_field("dependency_mappings", &self.dependency_mappings)?;
        state.serialize_field("validator", &self.validator)?;
        state.serialize_field("validation_status", &self.validation_status)?;
        state.serialize_field("project_inventory", &self.project_inventory)?;
        state.end()
    }
}

pub fn module_targets(spec: &ArchitectureSpec) -> Option<Vec<(String, ModuleTarget)>> {
    ModuleTarget::targets_from_spec(spec)
}

pub fn is_module_spec(spec: &ArchitectureSpec) -> bool {
    ModuleTarget::targets_from_spec(spec).is_some()
}

impl UniversalApplication {
    pub fn validate_module_spec(&self, spec: &ArchitectureSpec) -> Result<(), ApplicationError> {
        if ModuleTarget::targets_from_spec(spec).is_none() {
            return Err(ApplicationError::Unsupported(
                "supported module conversion specs use a backend target and optionally one shared target, each using python + dataclasses or rust + module".to_string(),
            ));
        }
        Ok(())
    }

    pub fn convert_typescript_module_for_spec(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
        destination: &Path,
    ) -> Result<Envelope<ModuleConversionResult>, ApplicationError> {
        self.convert_typescript_module_for_spec_cancellable(
            source,
            spec,
            destination,
            || false,
            || {},
        )
    }

    pub fn convert_typescript_module_for_spec_cancellable<C, P>(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
        destination: &Path,
        is_cancelled: C,
        before_publish: P,
    ) -> Result<Envelope<ModuleConversionResult>, ApplicationError>
    where
        C: Fn() -> bool,
        P: Fn(),
    {
        self.convert_typescript_module_for_spec_inner(
            source,
            spec,
            destination,
            None,
            ConversionHooks {
                is_cancelled: &is_cancelled,
                before_publish: &before_publish,
                external_frontend: None,
                external_resolver: None,
                external_validator: None,
                resolver_bundle_digest: None,
                validator_bundle_digest: None,
                targets_override: None,
            },
            None,
        )
    }

    pub fn convert_typescript_module_for_spec_with_backend(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
        destination: &Path,
        backend: &dyn ExternalBackend,
    ) -> Result<Envelope<ModuleConversionResult>, ApplicationError> {
        self.convert_typescript_module_for_spec_inner(
            source,
            spec,
            destination,
            None,
            ConversionHooks {
                is_cancelled: &|| false,
                before_publish: &|| {},
                external_frontend: None,
                external_resolver: None,
                external_validator: None,
                resolver_bundle_digest: None,
                validator_bundle_digest: None,
                targets_override: None,
            },
            Some(backend),
        )
    }

    pub fn convert_typescript_module_for_spec_with_frontend(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
        destination: &Path,
        frontend: &dyn ExternalFrontend,
    ) -> Result<Envelope<ModuleConversionResult>, ApplicationError> {
        self.convert_typescript_module_for_spec_inner(
            source,
            spec,
            destination,
            None,
            ConversionHooks {
                is_cancelled: &|| false,
                before_publish: &|| {},
                external_frontend: Some(frontend),
                external_resolver: None,
                external_validator: None,
                resolver_bundle_digest: None,
                validator_bundle_digest: None,
                targets_override: None,
            },
            None,
        )
    }

    /// Convert with any combination of process-isolated frontend and
    /// dependency-resolver plugins. Every plugin result is host-validated.
    pub fn convert_typescript_module_for_spec_with_plugins(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
        destination: &Path,
        plugins: ModulePluginSet<'_>,
    ) -> Result<Envelope<ModuleConversionResult>, ApplicationError> {
        self.convert_typescript_module_for_spec_inner(
            source,
            spec,
            destination,
            None,
            ConversionHooks {
                is_cancelled: &|| false,
                before_publish: &|| {},
                external_frontend: plugins.frontend,
                external_resolver: plugins.dependency_resolver,
                external_validator: plugins.validator,
                resolver_bundle_digest: plugins.bundle_identity.dependency_resolver,
                validator_bundle_digest: plugins.bundle_identity.validator,
                targets_override: None,
            },
            plugins.backend,
        )
    }

    pub fn convert_typescript_module_for_spec_cancellable_with_fingerprint<C, P>(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
        destination: &Path,
        expected_source_fingerprint: &str,
        is_cancelled: C,
        before_publish: P,
    ) -> Result<Envelope<ModuleConversionResult>, ApplicationError>
    where
        C: Fn() -> bool,
        P: Fn(),
    {
        self.convert_typescript_module_for_spec_inner(
            source,
            spec,
            destination,
            Some(expected_source_fingerprint),
            ConversionHooks {
                is_cancelled: &is_cancelled,
                before_publish: &before_publish,
                external_frontend: None,
                external_resolver: None,
                external_validator: None,
                resolver_bundle_digest: None,
                validator_bundle_digest: None,
                targets_override: None,
            },
            None,
        )
    }

    /// Convert with any combination of process-isolated plugins, a bound
    /// source fingerprint and cancellation hooks. This is the same pipeline as
    /// the CLI's `convert` dispatch, exposed for long-running callers such as
    /// MCP conversion jobs.
    #[allow(clippy::too_many_arguments)]
    pub fn convert_typescript_module_for_spec_cancellable_with_fingerprint_and_plugins<C, P>(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
        destination: &Path,
        expected_source_fingerprint: &str,
        plugins: ModulePluginSet<'_>,
        is_cancelled: C,
        before_publish: P,
    ) -> Result<Envelope<ModuleConversionResult>, ApplicationError>
    where
        C: Fn() -> bool,
        P: Fn(),
    {
        self.convert_typescript_module_for_spec_inner(
            source,
            spec,
            destination,
            Some(expected_source_fingerprint),
            ConversionHooks {
                is_cancelled: &is_cancelled,
                before_publish: &before_publish,
                external_frontend: plugins.frontend,
                external_resolver: plugins.dependency_resolver,
                external_validator: plugins.validator,
                resolver_bundle_digest: plugins.bundle_identity.dependency_resolver,
                validator_bundle_digest: plugins.bundle_identity.validator,
                targets_override: None,
            },
            plugins.backend,
        )
    }

    /// Converts a version-2 conversion specification with any positive number of
    /// independently configured outputs. All outputs share one analysis and are
    /// published atomically through the existing staged transaction.
    pub fn convert_module_for_conversion_spec(
        &self,
        source: &Path,
        conversion_spec: &ConversionSpec,
        destination: &Path,
    ) -> Result<Envelope<ModuleConversionResult>, ApplicationError> {
        // Mixed-language projects take the Project IR path; single-language
        // projects keep the existing pipeline byte-for-byte.
        let inventory = universal_project::read_project_inventory(source)?;
        let selection = Self::selection_from_conversion_spec(conversion_spec, &inventory)?;
        if selection.languages.len() > 1 {
            return self.convert_mixed_project_for_conversion_spec(
                source,
                conversion_spec,
                destination,
                &inventory,
                &selection,
            );
        }
        let targets =
            ModuleTarget::targets_from_conversion_spec(conversion_spec).ok_or_else(|| {
                ApplicationError::Unsupported(
                    "version-2 conversion specification has no supported module outputs"
                        .to_string(),
                )
            })?;
        let spec = ArchitectureSpec {
            schema_version: conversion_spec.schema_version,
            project_name: conversion_spec.project_name.clone(),
            mode: conversion_spec.mode.clone(),
            output_strategy: conversion_spec.output_strategy.clone(),
            targets: conversion_spec
                .outputs
                .iter()
                .map(|output| {
                    (
                        output.directory.clone(),
                        TargetSpec {
                            language: output.language.clone(),
                            framework: output.framework.clone(),
                            platform: output.platform.clone(),
                        },
                    )
                })
                .collect(),
        };
        // A selection that narrows a single language group to a subset of its
        // files must actually restrict conversion: route those files through
        // a frontend that only sees the selected paths. Unrestricted
        // selections keep the existing builtin pipeline byte-for-byte.
        let restricted_frontend;
        let external_frontend: Option<&dyn ExternalFrontend> = if selection.languages.len() == 1 {
            // Restricted whenever the selection is not every convertible file
            // in the project: either a subset of the language group's files,
            // or one language selected out of a mixed-language project (where
            // the builtin whole-project reader would refuse or over-read).
            let all_translatable = inventory
                .files
                .iter()
                .filter(|file| file.translatable)
                .map(|file| file.relative_path.clone())
                .collect::<BTreeSet<_>>();
            let selected = selection
                .selected_paths
                .iter()
                .cloned()
                .collect::<BTreeSet<_>>();
            if selected != all_translatable {
                restricted_frontend =
                    RestrictedFilesFrontend::new(&selection.languages[0], selected);
                Some(&restricted_frontend)
            } else {
                None
            }
        } else {
            None
        };
        let is_cancelled = || false;
        let before_publish = || {};
        self.convert_typescript_module_for_spec_inner(
            source,
            &spec,
            destination,
            None,
            ConversionHooks {
                is_cancelled: &is_cancelled,
                before_publish: &before_publish,
                external_frontend,
                external_resolver: None,
                external_validator: None,
                resolver_bundle_digest: None,
                validator_bundle_digest: None,
                targets_override: Some(targets),
            },
            None,
        )
    }

    fn selection_from_conversion_spec(
        spec: &ConversionSpec,
        inventory: &ProjectSourceInventory,
    ) -> Result<SelectionResolution, ApplicationError> {
        let mut request = SelectionRequest::default();
        match spec.sources.selection {
            SourceSelectionKind::Languages => {
                request.languages = spec.sources.languages.clone();
            }
            SourceSelectionKind::Components => {
                request.components = spec.sources.components.clone();
            }
            SourceSelectionKind::AllSupported => {}
        }
        request
            .resolve(inventory)
            .map_err(ApplicationError::Project)
    }

    /// Mixed-source conversion: inventory, compatibility preflight, multi-frontend
    /// execution and Project IR assembly, then one independently generated
    /// subproject per language group under each selected target directory.
    /// Service/component boundaries are preserved; nothing is flattened.
    fn convert_mixed_project_for_conversion_spec(
        &self,
        source: &Path,
        conversion_spec: &ConversionSpec,
        destination: &Path,
        inventory: &ProjectSourceInventory,
        selection: &SelectionResolution,
    ) -> Result<Envelope<ModuleConversionResult>, ApplicationError> {
        let targets =
            ModuleTarget::targets_from_conversion_spec(conversion_spec).ok_or_else(|| {
                ApplicationError::Unsupported(
                    "version-2 conversion specification has no supported module outputs"
                        .to_string(),
                )
            })?;
        if destination.exists() {
            return Err(ApplicationError::UnsafeOutput(format!(
                "{} already exists",
                destination.display()
            )));
        }
        let source_fingerprint_at_start = universal_project::file_fingerprint(source)?;
        let matrix = crate::compatibility_matrix(
            inventory,
            selection,
            &conversion_spec.outputs,
            conversion_spec.sources.unsupported_policy,
        );
        crate::preflight_decision(&matrix, conversion_spec.sources.unsupported_policy)
            .map_err(ApplicationError::Unsupported)?;
        let mut results = universal_project::run_frontends(
            inventory,
            selection,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .map_err(|error| ApplicationError::Unsupported(error.to_string()))?;
        results.sort_by(|a, b| a.group_id.cmp(&b.group_id));
        let project_ir = universal_project::assemble_project_ir(inventory, results.clone())
            .map_err(|error| ApplicationError::Unsupported(error.to_string()))?;
        let declaration_count: usize = results
            .iter()
            .map(|result| {
                result
                    .ir
                    .modules
                    .iter()
                    .map(|module| module.declarations.len())
                    .sum::<usize>()
            })
            .sum();

        let parent = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .canonicalize()?;
        let name = destination.file_name().ok_or_else(|| {
            ApplicationError::UnsafeOutput("destination must name a new directory".to_string())
        })?;
        let destination = parent.join(name);
        if destination.exists() {
            return Err(ApplicationError::UnsafeOutput(format!(
                "{} already exists",
                destination.display()
            )));
        }
        let nonce = unique_operation_nonce();
        let staging = parent.join(format!(
            ".universal-mixed-staging-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&staging)?;
        let mut staging_guard = StagingDirectory::new(staging);
        let temp_sources = parent.join(format!(
            ".universal-mixed-sources-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&temp_sources)?;

        struct MixedGeneration {
            files: Vec<String>,
            cache_statuses: Vec<String>,
            cache_files: Vec<String>,
        }
        let outcome: Result<MixedGeneration, ApplicationError> = (|| {
            let mut files: Vec<String> = Vec::new();
            let mut cache_statuses: Vec<String> = Vec::new();
            let mut cache_files: Vec<String> = Vec::new();
            for result in &results {
                let safe_group = result
                    .group_id
                    .chars()
                    .map(|ch| {
                        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                            ch
                        } else {
                            '-'
                        }
                    })
                    .collect::<String>();
                let group_source = temp_sources.join(&safe_group);
                for (_, relative) in &result.source_files {
                    let from = Path::new(&inventory.project_root.path).join(relative);
                    let to = group_source.join(relative);
                    if let Some(parent_dir) = to.parent() {
                        fs::create_dir_all(parent_dir)?;
                    }
                    fs::copy(&from, &to)?;
                }
                for output in &conversion_spec.outputs {
                    let _target = targets
                        .iter()
                        .find(|(directory, _)| directory == &output.directory)
                        .map(|(_, target)| target.clone())
                        .ok_or_else(|| {
                            ApplicationError::Unsupported(format!(
                                "no module target resolved for output `{}`",
                                output.id
                            ))
                        })?;
                    let group_spec = ArchitectureSpec {
                        schema_version: conversion_spec.schema_version,
                        project_name: conversion_spec.project_name.clone(),
                        mode: "convert".to_string(),
                        output_strategy: "new-directory".to_string(),
                        targets: BTreeMap::from([(
                            "backend".to_string(),
                            TargetSpec {
                                language: output.language.clone(),
                                framework: output.framework.clone(),
                                platform: output.platform.clone(),
                            },
                        )]),
                    };
                    let target_dir = staging_guard.path().join(&output.directory);
                    fs::create_dir_all(&target_dir)?;
                    let group_dest = target_dir.join(&result.language_id);
                    let is_cancelled = || false;
                    let before_publish = || {};
                    let environment = self.convert_typescript_module_for_spec_inner(
                        &group_source,
                        &group_spec,
                        &group_dest,
                        None,
                        ConversionHooks {
                            is_cancelled: &is_cancelled,
                            before_publish: &before_publish,
                            external_frontend: None,
                            external_resolver: None,
                            external_validator: None,
                            resolver_bundle_digest: None,
                            validator_bundle_digest: None,
                            targets_override: None,
                        },
                        None,
                    )?;
                    for file in &environment.data.files {
                        files.push(format!(
                            "{}/{}/{}",
                            output.directory.trim_matches('/'),
                            result.language_id,
                            file.trim_matches('/')
                        ));
                    }
                    cache_statuses.push(format!(
                        "{}/{}:{}",
                        output.directory, result.language_id, environment.data.output_cache_status
                    ));
                    for entry in &environment.data.output_cache_files {
                        cache_files.push(format!(
                            "{}/{}/{}",
                            output.directory.trim_matches('/'),
                            result.language_id,
                            entry
                        ));
                    }
                }
            }
            Ok(MixedGeneration {
                files,
                cache_statuses,
                cache_files,
            })
        })();
        let _ = fs::remove_dir_all(&temp_sources);
        let MixedGeneration {
            mut files,
            cache_statuses,
            cache_files,
        } = outcome?;

        let config_fingerprint = hex::encode(Sha256::digest(
            serde_json::to_vec(&serde_json::json!({
                "inventory_fingerprint": inventory.fingerprint,
                "languages": selection.languages,
                "outputs": conversion_spec.outputs.iter().map(|o| (&o.id, &o.directory)).collect::<Vec<_>>(),
            }))
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        ));
        let report_targets: Vec<serde_json::Value> = conversion_spec
            .outputs
            .iter()
            .map(|output| {
                serde_json::json!({
                    "id": output.id,
                    "directory": output.directory,
                    "target": crate::output_target_id(output),
                })
            })
            .collect();
        let groups: Vec<serde_json::Value> = results
            .iter()
            .map(|result| {
                serde_json::json!({
                    "group_id": result.group_id,
                    "language": result.language_id,
                    "component_id": result.component_id,
                    "frontend_id": result.frontend_id,
                    "frontend_version": result.frontend_version,
                    "files": result.source_files.iter().map(|(_, path)| path).collect::<Vec<_>>(),
                })
            })
            .collect();
        files.extend(
            [
                "project-inventory.json",
                "universal.manifest.json",
                "diagnostics.json",
                "provenance.json",
                "universal-report.md",
            ]
            .iter()
            .map(|name| name.to_string()),
        );
        write_file(
            &staging_guard.path().join("project-inventory.json"),
            &serde_json::to_string_pretty(&inventory.to_json())
                .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        )?;
        write_file(
            &staging_guard.path().join("universal.manifest.json"),
            &serde_json::to_string_pretty(&serde_json::json!({
                "schema_version": SCHEMA_VERSION,
                "status": "converted",
                "operation": "mixed-source-multi-target",
                "targets": &report_targets,
                "groups": &groups,
                "compatibility_matrix": &matrix,
                "source_fingerprint": inventory.fingerprint,
                "config_fingerprint": config_fingerprint,
                "declaration_count": declaration_count,
                "build_status": "not-run",
                "test_status": "not-run",
                "unsupported_features": ["cross-language calls are preserved as separate subprojects, not merged"],
            }))
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        )?;
        write_file(
            &staging_guard.path().join("diagnostics.json"),
            &serde_json::to_string_pretty(&serde_json::json!([{
                "code": "mixed-source-conversion",
                "severity": "warning",
                "stage": "planning",
                "message": "Each language group was generated as its own subproject under every selected target; component boundaries are preserved.",
                "remediation": "Review per-group manifests before integrating generated code."
            }]))
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        )?;
        write_file(
            &staging_guard.path().join("provenance.json"),
            &serde_json::to_string_pretty(&serde_json::json!({
                "schema_version": SCHEMA_VERSION,
                "operation": "mixed-source-multi-target",
                "targets": &report_targets,
                "groups": &groups,
                "source_fingerprint": inventory.fingerprint,
                "config_fingerprint": config_fingerprint,
                "declaration_count": declaration_count,
                "project_ir_schema_version": project_ir.schema_version,
            }))
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        )?;
        write_file(
            &staging_guard.path().join("universal-report.md"),
            &format!(
                "# UNIVERSAL Conversion Report\n\n- Operation: mixed-source to multi-target\n- Source fingerprint: {}\n- Languages: {}\n- Declarations: {}\n- Build status: not-run\n- Test status: not-run\n\nEach language group was generated as its own subproject under every selected target directory. Component boundaries are preserved; cross-language calls are not merged.\n",
                inventory.fingerprint,
                selection.languages.join(", "),
                declaration_count
            ),
        )?;
        if universal_project::file_fingerprint(source)? != source_fingerprint_at_start {
            return Err(ApplicationError::SourceChanged);
        }
        fs::rename(staging_guard.path(), &destination)?;
        staging_guard.mark_published();
        let output_fingerprint = universal_project::file_fingerprint(&destination)?;
        let all_contents: Vec<(String, Vec<u8>)> = selection
            .selected_files
            .iter()
            .filter_map(|file_id| inventory.files.iter().find(|file| &file.id == file_id))
            .map(|file| {
                let bytes =
                    fs::read(Path::new(&inventory.project_root.path).join(&file.relative_path))
                        .unwrap_or_default();
                (file.relative_path.clone(), bytes)
            })
            .collect();
        let first_ir = results
            .first()
            .map(|result| result.ir.clone())
            .ok_or_else(|| {
                ApplicationError::Unsupported(
                    "no language groups were selected for conversion".to_string(),
                )
            })?;
        let project_inventory = build_project_inventory(source, &first_ir, &all_contents)?;
        let target_label = conversion_spec
            .outputs
            .iter()
            .map(crate::output_target_id)
            .collect::<Vec<_>>()
            .join(",");
        Ok(Envelope {
            ok: true,
            status: "converted".to_string(),
            request_id: None,
            data: ModuleConversionResult {
                schema_version: SCHEMA_VERSION,
                destination: destination.to_string_lossy().to_string(),
                source_fingerprint: inventory.fingerprint.clone(),
                config_fingerprint,
                output_fingerprint,
                target: target_label,
                files,
                declaration_count,
                ir_cache_status: "mixed-project-ir".to_string(),
                output_cache_status: cache_statuses.join(","),
                output_cache_files: cache_files,
                build_status: "not-run".to_string(),
                test_status: "not-run".to_string(),
                dependency_resolver: None,
                dependency_mappings: Vec::new(),
                validator: None,
                validation_status: "not-run".to_string(),
                project_inventory,
            },
            diagnostics: vec![universal_core::Diagnostic {
                code: "mixed-source-conversion".to_string(),
                severity: universal_core::Severity::Warning,
                stage: "lowering".to_string(),
                message: "Mixed-source conversion preserves per-language subprojects; cross-language calls are not merged.".to_string(),
                remediation: Some("Review per-group outputs before integration.".to_string()),
            }],
            next_actions: vec!["run explicit local validation before integration".to_string()],
        })
    }

    fn convert_typescript_module_for_spec_inner<C, P>(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
        destination: &Path,
        expected_source_fingerprint: Option<&str>,
        hooks: ConversionHooks<'_, C, P>,
        external: Option<&dyn ExternalBackend>,
    ) -> Result<Envelope<ModuleConversionResult>, ApplicationError>
    where
        C: Fn() -> bool,
        P: Fn(),
    {
        let (is_cancelled, before_publish) = (hooks.is_cancelled, hooks.before_publish);
        let external_frontend = hooks.external_frontend;
        let external_resolver = hooks.external_resolver;
        let external_validator = hooks.external_validator;
        let resolver_bundle_digest = hooks.resolver_bundle_digest;
        let validator_bundle_digest = hooks.validator_bundle_digest;
        if hooks.targets_override.is_none() {
            self.validate_module_spec(spec)?;
        }
        if is_cancelled() {
            return Err(ApplicationError::Cancelled);
        }
        let targets = hooks
            .targets_override
            .clone()
            .or_else(|| ModuleTarget::targets_from_spec(spec))
            .ok_or_else(|| {
                ApplicationError::Unsupported(
                    "no module conversion backend is available for this specification".to_string(),
                )
            })?;
        if destination.exists() {
            return Err(ApplicationError::UnsafeOutput(format!(
                "{} already exists",
                destination.display()
            )));
        }
        let source_fingerprint = universal_project::file_fingerprint(source)?;
        if expected_source_fingerprint
            .is_some_and(|expected| expected != source_fingerprint.as_str())
        {
            return Err(ApplicationError::SourceChanged);
        }
        let inventory_sources: Vec<(String, Vec<u8>)>;
        let frontend_identity;
        let (ir, ir_cache_status) = match external_frontend {
            Some(frontend) => {
                let sources = universal_project::read_project_sources(source)?;
                if is_cancelled() {
                    return Err(ApplicationError::Cancelled);
                }
                let ir = frontend
                    .parse(&sources)
                    .map_err(ApplicationError::Unsupported)?;
                validate_external_frontend_ir(&ir, &sources)?;
                inventory_sources = sources;
                frontend_identity = serde_json::json!({
                    "kind": "external",
                    "id": frontend.id(),
                    "version": frontend.version(),
                    "bundle_sha256": frontend.bundle_digest(),
                });
                (ir, "bypass-external-frontend")
            }
            None => {
                let (language, sources) = universal_project::read_module_sources(source)?;
                frontend_identity = serde_json::json!({
                    "kind": "builtin",
                    "id": language.id(),
                    "compiler_version": env!("CARGO_PKG_VERSION"),
                });
                let extracted =
                    extract_module_ir_cached(&source_fingerprint, language.id(), &sources)
                        .map_err(|error| match error {
                            universal_project::ProjectError::Unsupported(message) => {
                                ApplicationError::Unsupported(message)
                            }
                            other => ApplicationError::Project(other),
                        })?;
                inventory_sources = sources;
                extracted
            }
        };
        if is_cancelled() {
            return Err(ApplicationError::Cancelled);
        }
        let validation = ir.validate();
        if !validation.is_valid() {
            let messages = validation
                .diagnostics
                .iter()
                .map(|diagnostic| diagnostic.message.as_str())
                .collect::<Vec<_>>()
                .join("; ");
            return Err(ApplicationError::Unsupported(format!(
                "semantic IR validation failed: {messages}"
            )));
        }
        let declaration_count = ir
            .modules
            .iter()
            .map(|module| module.declarations.len())
            .sum();
        if declaration_count == 0 {
            return Err(ApplicationError::Unsupported(
                "frontend produced no declarations from the selected sources".to_string(),
            ));
        }
        // Project-wide conversion model: what the source project contains,
        // what is convertible, and what this conversion does not handle.
        let project_inventory = build_project_inventory(source, &ir, &inventory_sources)?;
        if is_cancelled() {
            return Err(ApplicationError::Cancelled);
        }

        // Dependency resolution runs before staging is created, so a malformed
        // or failed plugin response can never leave partial output behind.
        let dependency_resolution = match external_resolver {
            Some(resolver) => {
                let analysis = self.analyze(source)?.data;
                let ecosystems = target_ecosystems(spec);
                Some(resolve_project_dependencies(
                    resolver,
                    &analysis,
                    &ecosystems,
                )?)
            }
            None => None,
        };
        let dependency_resolver_identity = dependency_resolution
            .as_ref()
            .and_then(|resolution| resolution.resolver.clone());
        let dependency_mappings = dependency_resolution
            .as_ref()
            .map(|resolution| resolution.mappings.clone())
            .unwrap_or_default();

        // Plugin identity participates in the config fingerprint and in every
        // output-cache key. A changed bundle digest therefore invalidates
        // cached output even when the source is unchanged.
        let backend_identity = match external {
            Some(backend) => serde_json::json!({
                "kind": "external",
                "id": backend.id(),
                "version": backend.version(),
                "bundle_sha256": backend.bundle_digest(),
            }),
            None => serde_json::Value::Null,
        };
        let validator_identity_pre = external_validator.map(|validator| {
            serde_json::json!({
                "id": validator.id(),
                "version": validator.version(),
                "bundle_sha256": validator_bundle_digest,
            })
        });
        let plugin_identity = serde_json::json!({
            "frontend": frontend_identity,
            "backend": backend_identity,
            "dependency_resolver": dependency_resolver_identity.as_ref().map(|identity| {
                serde_json::json!({
                    "id": identity,
                    "bundle_sha256": resolver_bundle_digest,
                })
            }),
            "validator": validator_identity_pre,
        });
        let ir_digest = ir_digest(&ir)?;
        // A plugin whose bundle identity is unknown could change under the same
        // key, so its output is generated every time instead of being reused.
        let output_cache_bypass = external.is_some_and(|backend| backend.bundle_digest().is_none());
        let output_cache_keys = targets
            .iter()
            .map(|(role, target)| {
                module_output_cache_key(
                    spec,
                    role,
                    target,
                    &ir,
                    &source_fingerprint,
                    &ir_digest,
                    &plugin_identity,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;

        let parent = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .canonicalize()?;
        let name = destination.file_name().ok_or_else(|| {
            ApplicationError::UnsafeOutput("destination must name a new directory".to_string())
        })?;
        let destination = parent.join(name);
        if destination.exists() {
            return Err(ApplicationError::UnsafeOutput(format!(
                "{} already exists",
                destination.display()
            )));
        }
        let nonce = unique_operation_nonce();
        let staging = parent.join(format!(
            ".universal-module-staging-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&staging)?;
        let mut staging_guard = StagingDirectory::new(staging);

        let mut files = Vec::new();
        let mut report_targets = Vec::new();
        // Per-file incremental state: the Python and Rust module targets have a
        // file set derivable from the IR, so every file is reused independently;
        // other backends keep whole-target reuse (their file set is only known
        // after generation).
        let incremental_index = module_incremental_index(&ir)?;
        let file_materials = targets
            .iter()
            .map(|(role, target)| {
                let base_digest =
                    module_output_base_digest(spec, role, target, &ir, &plugin_identity)?;
                Ok(ModuleFileKeyMaterial {
                    base_digest,
                    ir_digest: ir_digest.clone(),
                    module_inputs: incremental_index.module_inputs.clone(),
                })
            })
            .collect::<Result<Vec<_>, ApplicationError>>()?;
        let output_plans = targets
            .iter()
            .zip(&file_materials)
            .map(|((_, target), material)| plan_target_outputs(target, &ir, material))
            .collect::<Result<Vec<_>, _>>()?;
        let mut target_caches = Vec::with_capacity(targets.len());
        for (index, plan) in output_plans.iter().enumerate() {
            match plan {
                Some(planned) => {
                    let mut cached = Vec::with_capacity(planned.len());
                    let mut missing_owners = BTreeSet::new();
                    let mut hits = 0;
                    for file in planned {
                        let value = module_file_cache_lookup(&file.key, &file.relative_path);
                        if value.is_some() {
                            hits += 1;
                        } else if let Some(owner) = &file.owner {
                            missing_owners.insert(owner.clone());
                        }
                        cached.push(value);
                    }
                    target_caches.push(TargetOutputCache::Planned {
                        planned: planned.clone(),
                        cached,
                        missing_owners,
                        hits,
                    });
                }
                None => {
                    let cached = if output_cache_bypass {
                        crate::CacheCounters::record(&MODULE_OUTPUT_COUNTERS.bypassed);
                        None
                    } else {
                        module_output_cache_lookup(
                            module_output_cache(),
                            &MODULE_OUTPUT_COUNTERS,
                            &output_cache_keys[index],
                            &ir_digest,
                        )
                    };
                    target_caches.push(TargetOutputCache::Whole { cached });
                }
            }
        }
        // Independent target backends run on separate threads; the results are
        // written in the declared target order so output stays deterministic.
        // External backends are not required to be Send/Sync, so a run that
        // selects one generates sequentially; built-in targets stay parallel.
        let has_external = targets
            .iter()
            .any(|(_, target)| matches!(target, ModuleTarget::External(_)));
        let generated = if has_external {
            targets
                .iter()
                .enumerate()
                .map(|(index, (role, target))| {
                    let result =
                        generate_target_output(target, &ir, external, &target_caches[index]);
                    (role.clone(), target.clone(), result)
                })
                .collect::<Vec<_>>()
        } else {
            std::thread::scope(|scope| {
                let handles = targets
                    .iter()
                    .enumerate()
                    .map(|(index, (role, target))| {
                        let role = role.clone();
                        let target = target.clone();
                        let ir = &ir;
                        let cache = &target_caches[index];
                        scope.spawn(move || {
                            let result = generate_target_output(&target, ir, None, cache);
                            (role, target, result)
                        })
                    })
                    .collect::<Vec<_>>();
                handles
                    .into_iter()
                    .map(|handle| match handle.join() {
                        Ok(result) => result,
                        Err(_) => (
                            String::new(),
                            ModuleTarget::RustModule,
                            Err(PluginError::Failed(
                                "module generation thread panicked".to_string(),
                            )),
                        ),
                    })
                    .collect::<Vec<_>>()
            })
        };
        let mut output_cache_statuses = Vec::new();
        let mut output_cache_files = Vec::new();
        for (index, (role, target, generated)) in generated.into_iter().enumerate() {
            let role = &role;
            let target = &target;
            if is_cancelled() {
                return Err(ApplicationError::Cancelled);
            }
            let generated =
                generated.map_err(|error| ApplicationError::Unsupported(error.to_string()))?;
            let (generated, cache_status) = match (&target_caches[index], generated) {
                (
                    TargetOutputCache::Planned {
                        planned, cached, ..
                    },
                    GeneratedTarget::Generated(fresh),
                ) => {
                    let mut statuses = Vec::new();
                    let assembled = assemble_planned_output(planned, cached, fresh, &mut statuses)?;
                    let total = statuses.len();
                    let hits = statuses
                        .iter()
                        .filter(|status| status.ends_with(":hit"))
                        .count();
                    for status in statuses {
                        output_cache_files.push(format!("{role}:{status}"));
                    }
                    let label = if hits == total {
                        "hit"
                    } else if hits == 0 {
                        "miss"
                    } else {
                        "partial"
                    };
                    (assembled, format!("{label}[{hits}/{total}]"))
                }
                (TargetOutputCache::Planned { planned, .. }, GeneratedTarget::Reused(reused)) => {
                    for file in planned {
                        output_cache_files.push(format!("{role}:{}:hit", file.relative_path));
                    }
                    (reused, format!("hit[{}/{}]", planned.len(), planned.len()))
                }
                (TargetOutputCache::Whole { .. }, GeneratedTarget::Reused(reused)) => {
                    for file in &reused {
                        output_cache_files.push(format!("{role}:{}:hit", file.relative_path));
                    }
                    (reused, "hit".to_string())
                }
                (TargetOutputCache::Whole { .. }, GeneratedTarget::Generated(fresh)) => {
                    if output_cache_bypass {
                        for file in &fresh {
                            output_cache_files
                                .push(format!("{role}:{}:bypass", file.relative_path));
                        }
                        (fresh, "bypass".to_string())
                    } else {
                        module_output_cache_store(
                            module_output_cache(),
                            &MODULE_OUTPUT_COUNTERS,
                            output_cache_keys[index].clone(),
                            ir_digest.clone(),
                            fresh.clone(),
                        );
                        for file in &fresh {
                            output_cache_files.push(format!("{role}:{}:miss", file.relative_path));
                        }
                        (fresh, "miss".to_string())
                    }
                }
            };
            output_cache_statuses.push(format!("{role}:{cache_status}"));
            let target_root = staging_guard.path().join(role);
            fs::create_dir_all(&target_root)?;
            for file in generated {
                let relative_path = Path::new(&file.relative_path)
                    .strip_prefix("backend")
                    .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
                let relative_path = Path::new(role).join(relative_path);
                let generated_path = staging_guard.path().join(&relative_path);
                if let Some(parent) = generated_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                write_file(&generated_path, &file.contents)?;
                files.push(relative_path.to_string_lossy().replace('\\', "/"));
            }
            if *target == ModuleTarget::PythonDataclasses {
                write_file(
                    &target_root.join("pyproject.toml"),
                    "[project]\nname = \"universal-module\"\nversion = \"0.1.0\"\nrequires-python = \">=3.11\"\n",
                )?;
                files.push(
                    Path::new(role)
                        .join("pyproject.toml")
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
            if *target == ModuleTarget::RustModule {
                // A real Cargo package for the generated module tree: the library
                // root is `lib.rs` at this directory, and no dependency is invented.
                let package = cargo_package_name(&spec.project_name);
                write_file(
                    &target_root.join("Cargo.toml"),
                    &format!(
                        "[package]\nname = \"{package}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"lib.rs\"\n\n[dependencies]\n"
                    ),
                )?;
                files.push(
                    Path::new(role)
                        .join("Cargo.toml")
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
            report_targets.push(serde_json::json!({
                "role": role,
                "target": target.target_id()
            }));
        }
        let output_cache_status = output_cache_statuses.join(",");
        let target_ids = targets
            .iter()
            .map(|(_, target)| target.target_id())
            .collect::<Vec<_>>();

        // Validators receive read-only copies of the generated staged files.
        // A blocking finding returns before any report artifact or destination
        // is created, so the staging guard removes every partial file.
        let validator_report = match external_validator {
            Some(validator) => {
                let staged = files
                    .iter()
                    .map(|relative| {
                        let contents = fs::read(staging_guard.path().join(relative))?;
                        Ok((relative.clone(), contents))
                    })
                    .collect::<Result<Vec<_>, std::io::Error>>()?;
                Some(run_staged_validation(
                    validator,
                    &target_ids.join(","),
                    &staged,
                )?)
            }
            None => None,
        };
        if let Some(report) = &validator_report {
            if report.blocks_publication {
                let details = report
                    .blocking_findings()
                    .iter()
                    .map(|finding| {
                        format!(
                            "{} {}:{}: {}",
                            finding.code,
                            finding.path,
                            finding.line.unwrap_or(0),
                            finding.message
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(ApplicationError::Unsupported(format!(
                    "validator `{}` blocked publication: {details}",
                    report.validator
                )));
            }
        }
        let validator_identity = validator_report
            .as_ref()
            .map(|report| report.validator.clone());
        let validation_status = validator_report
            .as_ref()
            .map(|report| report.status.clone())
            .unwrap_or_else(|| "not-run".to_string());

        let config_fingerprint = hex::encode(Sha256::digest(
            serde_json::to_vec(&serde_json::json!({
                "schema_version": SCHEMA_VERSION,
                "project_name": spec.project_name,
                "source": "typescript-semantic-ir",
                "targets": &report_targets,
                "plugins": &plugin_identity,
                "dependency_resolver": &dependency_resolver_identity,
                "dependency_mappings": &dependency_mappings,
                "validator": &validator_identity,
                "validation_status": &validation_status
            }))
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        ));
        let operation_id = if targets.len() == 1 {
            match &targets[0].1 {
                ModuleTarget::PythonDataclasses => "typescript-to-python-module",
                ModuleTarget::RustModule => "typescript-to-rust-module",
                ModuleTarget::GoModule => "typescript-to-go-module",
                ModuleTarget::External(_) => "typescript-to-plugin-module",
            }
        } else {
            "typescript-to-multi-target-module"
        };
        files.extend(
            [
                "project-inventory.json",
                "universal.manifest.json",
                "diagnostics.json",
                "provenance.json",
                "universal-report.md",
            ]
            .into_iter()
            .map(str::to_string),
        );
        write_file(
            &staging_guard.path().join("project-inventory.json"),
            &serde_json::to_string_pretty(&project_inventory)
                .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        )?;
        let manifest = serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "status": "converted",
            "operation": operation_id,
            "target": target_ids.join(","),
            "targets": &report_targets,
            "plugins": &plugin_identity,
            "dependency_resolver": &dependency_resolver_identity,
            "dependency_mappings": &dependency_mappings,
            "validator": &validator_identity,
            "validation_status": &validation_status,
            "source_fingerprint": source_fingerprint,
            "config_fingerprint": config_fingerprint,
            "declaration_count": declaration_count,
            "semantic_ir_schema_version": ir.metadata.schema_version,
            "build_status": "not-run",
            "test_status": "not-run",
            "project_inventory": {
                "artifact": "project-inventory.json",
                "counts": &project_inventory.counts,
                "handled": &project_inventory.handled,
                "not_handled": &project_inventory.not_handled,
            },
            "unsupported_features": ["TypeScript constructs outside the supported frontend subset"]
        });
        write_file(
            &staging_guard.path().join("universal.manifest.json"),
            &serde_json::to_string_pretty(&manifest)
                .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        )?;
        let mut output_diagnostics = vec![serde_json::json!({
            "code":"partial-module-conversion",
            "severity":"warning",
            "stage":"lowering",
            "message":"Only declarations representable in the selected target were converted.",
            "remediation":"Review the frontend support boundary before integration."
        })];
        let copyable = project_inventory.assets_and_resources.len();
        let configuration = project_inventory.configuration_files.len();
        let secrets = project_inventory
            .files
            .iter()
            .filter(|file| file.kind == "secret")
            .count();
        if copyable + configuration + secrets > 0 {
            output_diagnostics.push(serde_json::json!({
                "code": "project-resources-not-migrated",
                "severity": "warning",
                "stage": "planning",
                "message": format!(
                    "{copyable} assets/resources, {configuration} configuration files and {secrets} secret files were classified but not migrated."
                ),
                "remediation": "Copy or rewrite them in the target project. Secrets and runtime configuration are never read or copied by this conversion."
            }));
        }
        if let Some(resolution) = &dependency_resolution {
            for diagnostic in &resolution.diagnostics {
                output_diagnostics.push(
                    serde_json::to_value(diagnostic)
                        .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
                );
            }
        }
        if let Some(report) = &validator_report {
            for finding in &report.findings {
                output_diagnostics.push(
                    serde_json::to_value(finding.as_diagnostic())
                        .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
                );
            }
        }
        write_file(
            &staging_guard.path().join("diagnostics.json"),
            &serde_json::to_string_pretty(&output_diagnostics)
                .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        )?;
        write_file(
            &staging_guard.path().join("provenance.json"),
            &serde_json::to_string_pretty(&serde_json::json!({
                "schema_version": SCHEMA_VERSION,
                "operation": operation_id,
                "source": "typescript-semantic-ir",
                "targets": &report_targets,
                "plugins": &plugin_identity,
                "dependency_resolver": &dependency_resolver_identity,
                "dependency_mappings": &dependency_mappings,
                "validator": &validator_identity,
                "validation_status": &validation_status,
                "source_fingerprint": source_fingerprint,
                "config_fingerprint": config_fingerprint,
                "ir_digest": ir_digest,
                "ir_version": ir.metadata.ir_version,
                "declaration_count": declaration_count
            }))
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        )?;
        let dependency_lines = if dependency_mappings.is_empty() {
            "- (no dependency mappings)".to_string()
        } else {
            dependency_mappings
                .iter()
                .map(|mapping| {
                    format!(
                        "- `{}` ({} -> {}): {} [{}] {}",
                        mapping.source,
                        mapping.source_ecosystem,
                        mapping.target_ecosystem,
                        mapping.target.as_deref().unwrap_or("-"),
                        mapping.status,
                        mapping.note
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let dependency_section = format!(
            "\n## Dependency mapping\n\n- Resolver: {}\n{dependency_lines}\n",
            dependency_resolver_identity.as_deref().unwrap_or("builtin")
        );
        let validator_section = match &validator_report {
            Some(report) => {
                let findings = if report.findings.is_empty() {
                    "- (no findings)".to_string()
                } else {
                    report
                        .findings
                        .iter()
                        .map(|finding| {
                            format!(
                                "- [{}] {} {}:{} {}",
                                finding.severity,
                                finding.code,
                                finding.path,
                                finding.line.unwrap_or(0),
                                finding.message
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                format!(
                    "\n## Validator\n\n- Validator: {}\n- Status: {}\n{findings}\n",
                    report.validator, report.status
                )
            }
            None => String::new(),
        };
        let count = |kind: &str| project_inventory.counts.get(kind).copied().unwrap_or(0);
        let not_handled_lines = project_inventory
            .not_handled
            .iter()
            .map(|item| format!("- {item}"))
            .collect::<Vec<_>>()
            .join("\n");
        let project_section = format!(
            "\n## Project inventory\n\n- Project kind: {}\n- Files classified: {}\n- Convertible source: {} (handled {})\n- Copyable resources: {}\n- Mappable configuration: {}\n- Manual migration: {}\n- Unsupported: {}\n- Modules: {} ({} declarations)\n- Entry points: {}\n- Application roles: {}\n- Environment references: {}\n- External API contracts: {}\n\n### Not handled by this conversion\n\n{not_handled_lines}\n",
            project_inventory.project_kind,
            project_inventory.files.len(),
            count("convertible-source"),
            count("handled-files"),
            count("copyable-resource"),
            count("mappable-configuration"),
            count("manual-migration"),
            count("unsupported"),
            count("modules"),
            count("declarations"),
            project_inventory.entry_points.len(),
            project_inventory.application_roles.join(", "),
            project_inventory.environment_references.len(),
            project_inventory.external_api_contracts.len(),
        );
        let plugin_section = format!(
            "\n## Plugins\n\n- Frontend: {}\n- Backend: {}\n- Frontend bundle SHA-256: {}\n- Backend bundle SHA-256: {}\n- Resolver bundle SHA-256: {}\n- Validator bundle SHA-256: {}\n",
            external_frontend
                .map(|frontend| match frontend.version() {
                    Some(version) => format!("{}@{version}", frontend.id()),
                    None => frontend.id().to_string(),
                })
                .unwrap_or_else(|| "builtin".to_string()),
            external.map(|backend| backend.id()).unwrap_or("builtin"),
            external_frontend
                .and_then(|frontend| frontend.bundle_digest())
                .unwrap_or("not-provided"),
            external
                .and_then(|backend| backend.bundle_digest())
                .unwrap_or("not-provided"),
            resolver_bundle_digest.unwrap_or("not-provided"),
            validator_bundle_digest.unwrap_or("not-provided"),
        );
        write_file(
            &staging_guard.path().join("universal-report.md"),
            &format!(
                "# UNIVERSAL Conversion Report\n\n- Operation: TypeScript module to {}\n- Source fingerprint: {source_fingerprint}\n- Declarations: {declaration_count}\n- Build status: not-run\n- Test status: not-run\n{dependency_section}{validator_section}{project_section}{plugin_section}\n## Support boundary\n\n- Exported interfaces, type aliases, enums, and typed functions within the documented subset.\n- Unsupported TypeScript constructs block conversion before output is published.\n",
                target_ids.join(", ")
            ),
        )?;

        before_publish();
        if is_cancelled() {
            return Err(ApplicationError::Cancelled);
        }
        if universal_project::file_fingerprint(source)? != source_fingerprint {
            return Err(ApplicationError::SourceChanged);
        }
        fs::rename(staging_guard.path(), &destination)?;
        staging_guard.mark_published();
        let output_fingerprint = universal_project::file_fingerprint(&destination)?;
        let result = ModuleConversionResult {
            schema_version: SCHEMA_VERSION,
            destination: destination.to_string_lossy().to_string(),
            source_fingerprint,
            config_fingerprint,
            output_fingerprint,
            target: target_ids.join(","),
            files,
            declaration_count,
            ir_cache_status: ir_cache_status.to_string(),
            output_cache_status,
            output_cache_files,
            build_status: "not-run".to_string(),
            test_status: "not-run".to_string(),
            dependency_resolver: dependency_resolver_identity,
            dependency_mappings,
            validator: validator_identity,
            validation_status,
            project_inventory,
        };
        let mut envelope_diagnostics = vec![universal_core::Diagnostic {
            code: "partial-module-conversion".to_string(),
            severity: universal_core::Severity::Warning,
            stage: "lowering".to_string(),
            message: "Only the supported TypeScript declaration subset was converted.".to_string(),
            remediation: Some(
                "Review unsupported constructs before integrating generated code.".to_string(),
            ),
        }];
        if let Some(report) = &validator_report {
            envelope_diagnostics.extend(report.findings.iter().map(|f| f.as_diagnostic()));
        }
        Ok(Envelope {
            ok: true,
            status: "converted".to_string(),
            request_id: None,
            data: result,
            diagnostics: envelope_diagnostics,
            next_actions: vec!["run explicit local validation before integration".to_string()],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir() -> PathBuf {
        // The wall clock can be coarse on Windows, so two parallel tests may read
        // the same nanosecond. A process-wide counter keeps every path unique.
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "universal-module-test-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn spec() -> ArchitectureSpec {
        ArchitectureSpec {
            schema_version: 1,
            project_name: "module-app".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([
                (
                    "backend".to_string(),
                    TargetSpec {
                        language: "python".to_string(),
                        framework: Some("dataclasses".to_string()),
                        platform: Some("server".to_string()),
                    },
                ),
                (
                    "shared".to_string(),
                    TargetSpec {
                        language: "rust".to_string(),
                        framework: Some("module".to_string()),
                        platform: Some("library".to_string()),
                    },
                ),
            ]),
            output_strategy: "new-directory".to_string(),
        }
    }

    const SOURCE: &str = r#"export interface User { id: number; name: string; active?: boolean; }
export interface Mixed { value: string; count: number; }
export enum Direction { Up, Down }
export type Score = number;
export function add(a: number, b: number): number {
  const total: number = a + b;
  return total;
}
export function classify(value: number): string {
  if (value > 0) {
    return "positive";
  }
  return "other";
}
export function sum(values: number[]): number {
  let total: number = 0;
  for (const item of values) {
    total = total + item;
  }
  if (!(total > 0)) {
    return 0 - total;
  }
  return total;
}
"#;

    #[test]
    fn python_map_and_set_literals_render_as_ordered_python_collections() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("collections_app.py"),
            "def ordered() -> int:\n    d: dict[int, int] = {2: 20, 1: 10}\n    total: int = 0\n    for k in d:\n        total = total * 10 + d[k]\n    return total\n\ndef set_sum() -> int:\n    s: set[int] = {3, 1, 2}\n    total: int = 0\n    for x in s:\n        total = total + x\n    return total\n",
        )
        .unwrap();
        let sources = universal_project::read_python_sources(&source).unwrap();
        let ir = universal_project::extract_python_semantic_ir(&sources).unwrap();
        let kinds = ir.modules[0]
            .declarations
            .iter()
            .filter_map(|declaration| match &declaration.kind {
                DeclarationKind::Function(function) => function.body.as_ref(),
                _ => None,
            })
            .flat_map(body_expressions)
            .collect::<Vec<_>>();
        assert!(
            kinds.contains(&"map".to_string()),
            "non-string dict literal must lower to Map: {kinds:?}"
        );
        assert!(
            kinds.contains(&"set".to_string()),
            "set literal must lower to Set: {kinds:?}"
        );

        let files = generate_python_project(&ir, None).unwrap();
        let output = root.join("generated");
        for file in &files {
            let path = output.join(&file.relative_path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, &file.contents).unwrap();
        }
        let python = std::process::Command::new("python")
            .args([
                "-I",
                "-B",
                "-c",
                "import sys; sys.path.insert(0, 'backend'); import collections_app; assert collections_app.ordered() == 210, collections_app.ordered(); assert collections_app.set_sum() == 6, collections_app.set_sum()",
            ])
            .current_dir(&output)
            .output()
            .unwrap();
        assert!(
            python.status.success(),
            "generated Python failed: {}",
            String::from_utf8_lossy(&python.stderr)
        );
        fs::remove_dir_all(root).unwrap();
    }

    fn body_expressions(statement: &Statement) -> Vec<String> {
        let mut kinds = Vec::new();
        match &statement.kind {
            StatementKind::Block { statements } => {
                for statement in statements {
                    kinds.extend(body_expressions(statement));
                }
            }
            StatementKind::Let {
                initializer: Some(initializer),
                ..
            } => kinds.extend(expression_kinds(initializer)),
            StatementKind::Expression { expression } => kinds.extend(expression_kinds(expression)),
            StatementKind::Return { value: Some(value) } => {
                kinds.extend(expression_kinds(value));
            }
            StatementKind::ForEach { body, .. } | StatementKind::While { body, .. } => {
                kinds.extend(body_expressions(body));
            }
            StatementKind::Assignment { value, .. } => kinds.extend(expression_kinds(value)),
            _ => {}
        }
        kinds
    }

    fn expression_kinds(expression: &Expression) -> Vec<String> {
        let mut kinds = vec![match &expression.kind {
            ExpressionKind::Map { .. } => "map",
            ExpressionKind::Set { .. } => "set",
            _ => "",
        }
        .to_string()];
        kinds.retain(|kind| !kind.is_empty());
        kinds
    }

    #[test]
    fn converts_a_typescript_module_to_python_and_rust() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("models.ts"), SOURCE).unwrap();
        let output = root.join("generated");

        let result = UniversalApplication
            .convert_typescript_module_for_spec(&source, &spec(), &output)
            .unwrap();

        assert_eq!(result.data.target, "python-dataclasses,rust-module");
        assert_eq!(result.data.declaration_count, 7);
        for path in [
            "backend/models.py",
            "backend/pyproject.toml",
            "shared/models.rs",
            "shared/Cargo.toml",
            "universal.manifest.json",
            "diagnostics.json",
            "provenance.json",
            "universal-report.md",
        ] {
            assert!(output.join(path).is_file(), "missing {path}");
        }

        let python = fs::read_to_string(output.join("backend/models.py")).unwrap();
        assert!(python.contains("class User:"));
        assert!(python.contains("class Direction(Enum):"));
        assert!(python.contains("Score = float"));
        assert!(python.contains("def add(a: float, b: float) -> float:"));

        let python_run = std::process::Command::new("python")
            .args([
                "-I",
                "-B",
                "-c",
                "import sys; sys.path.insert(0, 'backend'); import models; assert models.add(1, 2) == 3; assert models.classify(1) == 'positive'; assert models.classify(-1) == 'other'; assert models.sum([1, 2]) == 3; assert models.sum([]) == 0; assert models.Direction.Up != models.Direction.Down; assert models.User(1, 'x').active is None",
            ])
            .current_dir(&output)
            .output()
            .unwrap();
        assert!(
            python_run.status.success(),
            "generated Python failed: {}",
            String::from_utf8_lossy(&python_run.stderr)
        );

        let compile = std::process::Command::new("rustc")
            .args([
                "--edition=2021",
                "--crate-type=lib",
                "--emit=metadata",
                "--crate-name=universal_module_validation",
                "--out-dir",
            ])
            .arg(&root)
            .arg(output.join("shared/models.rs"))
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "generated Rust did not compile: {}",
            String::from_utf8_lossy(&compile.stderr)
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn python_backend_supports_unions_while_rust_blocks_them() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface Mixed { value: string | number; }\n",
        )
        .unwrap();

        let python_spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "union-app".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "python".to_string(),
                    framework: Some("dataclasses".to_string()),
                    platform: Some("server".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };
        let python_output = root.join("python");
        UniversalApplication
            .convert_typescript_module_for_spec(&source, &python_spec, &python_output)
            .unwrap();
        let generated = fs::read_to_string(python_output.join("backend/models.py")).unwrap();
        assert!(generated.contains("value: str | float"), "{generated}");

        let rust_spec = ArchitectureSpec {
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "rust".to_string(),
                    framework: Some("module".to_string()),
                    platform: Some("library".to_string()),
                },
            )]),
            ..python_spec
        };
        let rust_output = root.join("rust");
        let error = UniversalApplication
            .convert_typescript_module_for_spec(&source, &rust_spec, &rust_output)
            .unwrap_err();
        assert!(matches!(error, ApplicationError::Unsupported(_)), "{error}");
        assert!(!rust_output.exists());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn parallel_target_generation_is_deterministic_and_caches_the_ir() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("models.ts"), SOURCE).unwrap();

        let first = UniversalApplication
            .convert_typescript_module_for_spec(&source, &spec(), &root.join("first"))
            .unwrap();
        let second = UniversalApplication
            .convert_typescript_module_for_spec(&source, &spec(), &root.join("second"))
            .unwrap();

        assert_eq!(
            first.data.output_fingerprint, second.data.output_fingerprint,
            "parallel generation must produce identical output"
        );
        assert_eq!(second.data.ir_cache_status, "hit");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn blocks_unsupported_constructs_before_publishing_output() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export function loop(value: string): string {\n  do {} while (false);\n  return value;\n}\n",
        )
        .unwrap();
        let output = root.join("generated");

        let error = UniversalApplication
            .convert_typescript_module_for_spec(&source, &spec(), &output)
            .unwrap_err();

        assert!(matches!(error, ApplicationError::Unsupported(_)), "{error}");
        assert!(!output.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn converts_classes_and_member_access_to_python_and_rust() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            r#"export class Counter {
  constructor(public value: number) {
  }
  public increment(amount: number): number {
    const next: number = this.value + amount;
    return next;
  }
}
export function describe(count: Counter): string {
  if (count.value > 0) {
    return "positive";
  }
  return "other";
}
"#,
        )
        .unwrap();
        let output = root.join("generated");

        let result = UniversalApplication
            .convert_typescript_module_for_spec(&source, &spec(), &output)
            .unwrap();

        assert_eq!(result.data.declaration_count, 2);
        let python = fs::read_to_string(output.join("backend/models.py")).unwrap();
        assert!(python.contains("class Counter:"), "{python}");
        assert!(python.contains("self.value = value"), "{python}");
        assert!(
            python.contains("def increment(self, amount: float) -> float:"),
            "{python}"
        );

        let python_run = std::process::Command::new("python")
            .args([
                "-I",
                "-B",
                "-c",
                "import sys; sys.path.insert(0, 'backend'); import models; assert models.Counter(2).increment(3) == 5; assert models.describe(models.Counter(1)) == 'positive'; assert models.describe(models.Counter(0)) == 'other'",
            ])
            .current_dir(&output)
            .output()
            .unwrap();
        assert!(
            python_run.status.success(),
            "generated Python failed: {}",
            String::from_utf8_lossy(&python_run.stderr)
        );

        let compile = std::process::Command::new("rustc")
            .args([
                "--edition=2021",
                "--crate-type=lib",
                "--emit=metadata",
                "--crate-name=universal_class_validation",
                "--out-dir",
            ])
            .arg(&root)
            .arg(output.join("shared/models.rs"))
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "generated Rust did not compile: {}",
            String::from_utf8_lossy(&compile.stderr)
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn preserves_python_inheritance_order_and_exception_flow() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            r#"export class Base {
  constructor(public value: number) {
  }
}
export class Derived extends Base {
  public doubled(): number {
    return this.value * 2;
  }
}
export function classify(value: number): string {
  try {
    switch (value) {
      case 1:
        return "one";
      default:
        return "many";
    }
  } catch (error) {
    return "error";
  }
}
"#,
        )
        .unwrap();
        let output = root.join("generated");
        let python_spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "inheritance".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "python".to_string(),
                    framework: Some("dataclasses".to_string()),
                    platform: Some("server".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };

        UniversalApplication
            .convert_typescript_module_for_spec(&source, &python_spec, &output)
            .unwrap();

        let python = fs::read_to_string(output.join("backend/models.py")).unwrap();
        let base = python.find("class Base").unwrap();
        let derived = python.find("class Derived(Base)").unwrap();
        assert!(
            base < derived,
            "base class must be emitted first:\n{python}"
        );
        assert!(
            python.contains("except Exception as _universal_caught:")
                && python.contains("error = _universal_caught.universal_value"),
            "{python}"
        );
        let python_run = std::process::Command::new("python")
            .args([
                "-I",
                "-B",
                "-c",
                "import sys; sys.path.insert(0, 'backend'); import models; assert models.Derived(3).doubled() == 6; assert models.classify(1) == 'one'; assert models.classify(2) == 'many'",
            ])
            .current_dir(&output)
            .output()
            .unwrap();
        assert!(
            python_run.status.success(),
            "generated Python failed: {}",
            String::from_utf8_lossy(&python_run.stderr)
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn converts_multi_file_projects_preserving_structure_and_cross_file_imports() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir_all(source.join("src")).unwrap();
        fs::write(
            source.join("src/types.ts"),
            "export interface Profile { name: string; }\n",
        )
        .unwrap();
        fs::write(
            source.join("src/app.ts"),
            "import type { Profile } from \"./types\";\nexport function label(profile: Profile): string {\n  return profile.name;\n}\n",
        )
        .unwrap();
        fs::write(
            source.join("main.ts"),
            "import { label } from \"./src/app\";\nimport type { Profile } from \"./src/types\";\nexport function run(profile: Profile): string {\n  return label(profile);\n}\n",
        )
        .unwrap();
        let output = root.join("generated");

        UniversalApplication
            .convert_typescript_module_for_spec(&source, &spec(), &output)
            .unwrap();

        for path in [
            "backend/__init__.py",
            "backend/src/__init__.py",
            "backend/src/types.py",
            "backend/src/app.py",
            "backend/main.py",
            "shared/lib.rs",
            "shared/src/types.rs",
            "shared/src/app.rs",
            "shared/main.rs",
        ] {
            assert!(output.join(path).is_file(), "missing {path}");
        }
        let app = fs::read_to_string(output.join("backend/src/app.py")).unwrap();
        assert!(app.contains("from .types import Profile"), "{app}");
        let main = fs::read_to_string(output.join("backend/main.py")).unwrap();
        assert!(main.contains("from .src.app import label"), "{main}");
        assert!(main.contains("from .src.types import Profile"), "{main}");
        let rust_main = fs::read_to_string(output.join("shared/main.rs")).unwrap();
        assert!(
            rust_main.contains("use crate::src_app::label;"),
            "{rust_main}"
        );
        assert!(
            rust_main.contains("use crate::src_types::Profile;"),
            "{rust_main}"
        );

        let python_run = std::process::Command::new("python")
            .args([
                "-I",
                "-B",
                "-c",
                "import sys; sys.path.insert(0, '.'); import backend.main as m; assert m.run(m.Profile('x')) == 'x'",
            ])
            .current_dir(&output)
            .output()
            .unwrap();
        assert!(
            python_run.status.success(),
            "generated Python project failed: {}",
            String::from_utf8_lossy(&python_run.stderr)
        );

        let compile = std::process::Command::new("rustc")
            .args([
                "--edition=2021",
                "--crate-type=lib",
                "--emit=metadata",
                "--crate-name=universal_project_validation",
                "--out-dir",
            ])
            .arg(&root)
            .arg(output.join("shared/lib.rs"))
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "generated Rust project did not compile: {}",
            String::from_utf8_lossy(&compile.stderr)
        );

        fs::remove_dir_all(root).unwrap();
    }

    struct FixtureBackend {
        files: Vec<GeneratedFile>,
    }

    impl ExternalBackend for FixtureBackend {
        fn id(&self) -> &str {
            "fixture-plugin"
        }

        fn generate(&self, ir: &SemanticIr) -> Result<Vec<GeneratedFile>, String> {
            if ir.modules.is_empty() {
                return Err("no modules were provided".to_string());
            }
            Ok(self.files.clone())
        }
    }

    fn plugin_spec() -> ArchitectureSpec {
        ArchitectureSpec {
            schema_version: 1,
            project_name: "plugin-app".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "python".to_string(),
                    framework: Some("plugin:fixture-plugin".to_string()),
                    platform: None,
                },
            )]),
            output_strategy: "new-directory".to_string(),
        }
    }

    #[test]
    fn blocks_switch_fallthrough_array_conditions_and_rust_field_mutation() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();

        fs::write(
            source.join("models.ts"),
            "export function pick(value: number): number {\n  switch (value) {\n    case 1:\n      value = 2;\n    default:\n      return value;\n  }\n}\n",
        )
        .unwrap();
        let error = UniversalApplication
            .convert_typescript_module_for_spec(&source, &spec(), &root.join("fallthrough"))
            .unwrap_err();
        assert!(matches!(error, ApplicationError::Unsupported(_)), "{error}");
        assert!(!root.join("fallthrough").exists());

        fs::write(
            source.join("models.ts"),
            "export function first(values: number[]): number {\n  if (values) {\n    return values[0];\n  }\n  return 0;\n}\n",
        )
        .unwrap();
        let error = UniversalApplication
            .convert_typescript_module_for_spec(&source, &spec(), &root.join("truthiness"))
            .unwrap_err();
        assert!(error.to_string().contains("truthiness"), "{error}");
        assert!(!root.join("truthiness").exists());

        fs::write(
            source.join("models.ts"),
            "export class Accumulator {\n  constructor(public total: number) {\n  }\n  public add(amount: number): number {\n    this.total = this.total + amount;\n    return this.total;\n  }\n}\n",
        )
        .unwrap();
        // Field mutation is lowered to an exclusive `&mut self` receiver.
        UniversalApplication
            .convert_typescript_module_for_spec(&source, &spec(), &root.join("mutation"))
            .unwrap();
        let generated = fs::read_dir(root.join("mutation/shared"))
            .unwrap()
            .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap_or_default())
            .collect::<String>();
        assert!(generated.contains("fn add(&mut self"), "{generated}");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn external_plugin_backend_participates_in_conversion() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface PluginModel { id: string; }\n",
        )
        .unwrap();
        let output = root.join("generated");
        let backend = FixtureBackend {
            files: vec![GeneratedFile {
                relative_path: "backend/plugin.txt".to_string(),
                contents: "from plugin\n".to_string(),
            }],
        };

        let result = UniversalApplication
            .convert_typescript_module_for_spec_with_backend(
                &source,
                &plugin_spec(),
                &output,
                &backend,
            )
            .unwrap();

        assert_eq!(result.data.target, "fixture-plugin");
        assert_eq!(
            fs::read_to_string(output.join("backend/plugin.txt")).unwrap(),
            "from plugin\n"
        );

        let missing = UniversalApplication
            .convert_typescript_module_for_spec(&source, &plugin_spec(), &root.join("missing"))
            .unwrap_err();
        assert!(
            matches!(missing, ApplicationError::Unsupported(_)),
            "{missing}"
        );
        assert!(!root.join("missing").exists());

        let unsafe_output = root.join("unsafe");
        let unsafe_backend = FixtureBackend {
            files: vec![GeneratedFile {
                relative_path: "../escape.txt".to_string(),
                contents: "escape\n".to_string(),
            }],
        };
        let rejected = UniversalApplication
            .convert_typescript_module_for_spec_with_backend(
                &source,
                &plugin_spec(),
                &unsafe_output,
                &unsafe_backend,
            )
            .unwrap_err();
        assert!(
            matches!(rejected, ApplicationError::Unsupported(_)),
            "{rejected}"
        );
        assert!(!unsafe_output.exists());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn converts_python_sources_to_compiling_and_running_rust() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.py"),
            "class Counter:\n    def __init__(self, value: int) -> None:\n        self.value = value\n\n    def increment(self, amount: int) -> int:\n        next_value: int = self.value + amount\n        return next_value\n\ndef classify(value: int) -> str:\n    if value > 0:\n        return \"positive\"\n    return \"other\"\n",
        )
        .unwrap();
        let rust_spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "python-to-rust".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "rust".to_string(),
                    framework: Some("module".to_string()),
                    platform: Some("library".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };
        let output = root.join("generated");

        let result = UniversalApplication
            .convert_typescript_module_for_spec(&source, &rust_spec, &output)
            .unwrap();

        assert_eq!(result.data.target, "rust-module");
        assert!(output.join("backend/lib.rs").is_file());
        assert!(output.join("backend/models.rs").is_file());

        let python = std::process::Command::new("python")
            .args([
                "-I",
                "-B",
                "-c",
                "import sys; sys.path.insert(0, '.'); import models; assert models.Counter(2).increment(3) == 5; assert models.classify(1) == 'positive'; assert models.classify(-1) == 'other'",
            ])
            .current_dir(&source)
            .output()
            .unwrap();
        assert!(
            python.status.success(),
            "source Python failed: {}",
            String::from_utf8_lossy(&python.stderr)
        );

        fs::write(
            output.join("backend/driver.rs"),
            "mod models;\nfn main() {\n    let counter = models::Counter::new(2);\n    assert_eq!(counter.increment(3), 5);\n    assert_eq!(models::classify(1), \"positive\");\n    assert_eq!(models::classify(-1), \"other\");\n}\n",
        )
        .unwrap();
        let compile = std::process::Command::new("rustc")
            .args([
                "--edition=2021",
                "--crate-name=universal_python_source_validation",
                "-o",
            ])
            .arg(root.join("driver.exe"))
            .arg(output.join("backend/driver.rs"))
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "generated Rust did not compile: {}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let run = std::process::Command::new(root.join("driver.exe"))
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "generated Rust failed: {}",
            String::from_utf8_lossy(&run.stderr)
        );

        fs::remove_dir_all(root).unwrap();
    }

    struct FixtureDependencyResolver {
        invalid_status: bool,
    }

    impl crate::ExternalDependencyResolver for FixtureDependencyResolver {
        fn id(&self) -> &str {
            "fixture-resolver"
        }

        fn version(&self) -> &str {
            "0.1.0"
        }

        fn resolve(
            &self,
            request: &crate::DependencyResolutionRequest,
        ) -> Result<serde_json::Value, String> {
            let mappings = request
                .dependencies
                .iter()
                .map(|dependency| {
                    if self.invalid_status {
                        return serde_json::json!({
                            "source_ecosystem": request.source_ecosystem,
                            "source": dependency.name,
                            "target_ecosystem": request.target_ecosystem,
                            "status": "bogus"
                        });
                    }
                    if dependency.name == "express" {
                        serde_json::json!({
                            "source_ecosystem": request.source_ecosystem,
                            "source": dependency.name,
                            "target_ecosystem": request.target_ecosystem,
                            "target": format!("fixture-express-{}", request.target_ecosystem),
                            "status": "compatible",
                            "rationale": "fixture mapping"
                        })
                    } else {
                        serde_json::json!({
                            "source_ecosystem": request.source_ecosystem,
                            "source": dependency.name,
                            "target_ecosystem": request.target_ecosystem,
                            "status": "unavailable",
                            "rationale": "no fixture mapping"
                        })
                    }
                })
                .collect::<Vec<_>>();
            Ok(serde_json::json!({
                "protocol_version": 1,
                "plugin": {"id": "fixture-resolver", "version": "0.1.0"},
                "mappings": mappings
            }))
        }
    }

    fn write_resolver_source(root: &std::path::Path) -> std::path::PathBuf {
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface Model { id: string; }\n",
        )
        .unwrap();
        fs::write(
            source.join("package.json"),
            r#"{"dependencies":{"express":"^4.18.0","unknown-package":"1.0.0"}}"#,
        )
        .unwrap();
        source
    }

    #[test]
    fn dependency_resolver_mappings_reach_result_manifest_and_report() {
        let root = temp_dir();
        let source = write_resolver_source(&root);
        let output = root.join("generated");
        let resolver = FixtureDependencyResolver {
            invalid_status: false,
        };
        let result = UniversalApplication
            .convert_typescript_module_for_spec_with_plugins(
                &source,
                &spec(),
                &output,
                ModulePluginSet {
                    frontend: None,
                    backend: None,
                    dependency_resolver: Some(&resolver),
                    validator: None,
                    ..Default::default()
                },
            )
            .unwrap();

        assert_eq!(
            result.data.dependency_resolver.as_deref(),
            Some("fixture-resolver@0.1.0")
        );
        let express = result
            .data
            .dependency_mappings
            .iter()
            .find(|mapping| mapping.source == "express")
            .unwrap();
        assert!(
            express
                .target
                .as_deref()
                .unwrap()
                .starts_with("fixture-express-"),
            "{express:?}"
        );
        assert_eq!(express.provenance, "fixture-resolver@0.1.0");

        let manifest = fs::read_to_string(output.join("universal.manifest.json")).unwrap();
        assert!(manifest.contains("fixture-express-pip"), "{manifest}");
        assert!(manifest.contains("fixture-express-cargo"), "{manifest}");
        let report = fs::read_to_string(output.join("universal-report.md")).unwrap();
        assert!(report.contains("## Dependency mapping"), "{report}");
        assert!(report.contains("fixture-express-pip"), "{report}");
        let diagnostics = fs::read_to_string(output.join("diagnostics.json")).unwrap();
        assert!(
            diagnostics.contains("dependency-unavailable"),
            "{diagnostics}"
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejected_dependency_resolver_response_publishes_nothing() {
        let root = temp_dir();
        let source = write_resolver_source(&root);
        let output = root.join("generated");
        let resolver = FixtureDependencyResolver {
            invalid_status: true,
        };
        let error = UniversalApplication
            .convert_typescript_module_for_spec_with_plugins(
                &source,
                &spec(),
                &output,
                ModulePluginSet {
                    frontend: None,
                    backend: None,
                    dependency_resolver: Some(&resolver),
                    validator: None,
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(matches!(error, ApplicationError::Unsupported(_)), "{error}");
        assert!(!output.exists());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_unfaithful_rust_lowering_for_indexing_logical_operands_and_zero_division() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        let rust_spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "semantic-refusal".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "rust".to_string(),
                    framework: Some("module".to_string()),
                    platform: Some("library".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };
        let cases = [
            (
                "negative array index",
                "export function first(values: number[]): number { return values[-1]; }\n",
            ),
            (
                "logical operand",
                "export function pick(a: number, b: number): number { return a && b; }\n",
            ),
            (
                "zero division",
                "export function half(x: number): number { return x / 0; }\n",
            ),
            (
                "collection alias",
                "export function probe(values: number[]): number[] { let copy: number[] = values; return copy; }\n",
            ),
            (
                // Optional truthiness differs: JavaScript tests null-ness only
                // for objects, but `0` and `""` are falsy too.
                "optional condition",
                "export function check(value: number | null): number { if (value) { return 1; } return 0; }\n",
            ),
        ];
        for (index, (label, text)) in cases.iter().enumerate() {
            fs::write(source.join("models.ts"), text).unwrap();
            let output = root.join(format!("out-{index}"));
            let error = UniversalApplication
                .convert_typescript_module_for_spec(&source, &rust_spec, &output)
                .unwrap_err();
            assert!(
                matches!(error, ApplicationError::Unsupported(_)),
                "{label}: {error}"
            );
            assert!(!output.exists(), "{label}: output must not be published");
        }

        // Boolean identifiers are provably valid Rust conditions.
        fs::write(
            source.join("models.ts"),
            "export function check(flag: boolean): number { if (flag) { return 1; } return 0; }\n",
        )
        .unwrap();
        let boolean_output = root.join("boolean-condition");
        UniversalApplication
            .convert_typescript_module_for_spec(&source, &rust_spec, &boolean_output)
            .unwrap();
        let generated = fs::read_to_string(boolean_output.join("backend/models.rs")).unwrap();
        assert!(generated.contains("if flag {"), "{generated}");

        // Number truthiness agrees between the languages and is now lowered.
        fs::write(
            source.join("models.ts"),
            "export function check(value: number): number { if (value) { return 1; } return 0; }\n",
        )
        .unwrap();
        let numeric_output = root.join("numeric-condition");
        UniversalApplication
            .convert_typescript_module_for_spec(&source, &rust_spec, &numeric_output)
            .unwrap();
        let generated = fs::read_to_string(numeric_output.join("backend/models.rs")).unwrap();
        assert!(generated.contains("if (value != 0.0) {"), "{generated}");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_unfaithful_python_rust_lowering_for_big_integers_and_truthy_conditions() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        let rust_spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "python-semantic-refusal".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "rust".to_string(),
                    framework: Some("module".to_string()),
                    platform: Some("library".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };
        let cases = [
            (
                "big integer",
                "def big() -> int:\n    return 9223372036854775808\n",
            ),
            // Optional and collection truthiness differ from Rust's needs.
            (
                "optional if",
                "def check(value: int | None) -> int:\n    if value:\n        return 1\n    return 0\n",
            ),
            (
                "collection while",
                "def count(values: list[int]) -> int:\n    while values:\n        values = []\n    return 0\n",
            ),
        ];
        for (index, (label, text)) in cases.iter().enumerate() {
            fs::write(source.join("models.py"), text).unwrap();
            let output = root.join(format!("out-{index}"));
            let error = UniversalApplication
                .convert_typescript_module_for_spec(&source, &rust_spec, &output)
                .unwrap_err();
            assert!(
                matches!(error, ApplicationError::Unsupported(_)),
                "{label}: {error}"
            );
            assert!(!output.exists(), "{label}: output must not be published");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn optional_none_comparisons_and_returns_lower_to_rust_option_semantics() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.py"),
            "def check(value: int | None) -> bool:\n    return value == None\n\ndef maybe(flag: bool) -> int | None:\n    if flag:\n        return 1\n    return None\n",
        )
        .unwrap();
        let output = root.join("generated");
        UniversalApplication
            .convert_typescript_module_for_spec(
                &source,
                &ArchitectureSpec {
                    schema_version: 1,
                    project_name: "optional-none".to_string(),
                    mode: "convert".to_string(),
                    targets: BTreeMap::from([(
                        "backend".to_string(),
                        TargetSpec {
                            language: "rust".to_string(),
                            framework: Some("module".to_string()),
                            platform: Some("library".to_string()),
                        },
                    )]),
                    output_strategy: "new-directory".to_string(),
                },
                &output,
            )
            .unwrap();
        let generated = fs::read_to_string(output.join("backend/models.rs")).unwrap();
        assert!(generated.contains(".is_none()"), "{generated}");
        assert!(generated.contains("return None;"), "{generated}");
        let compile = std::process::Command::new("rustc")
            .args([
                "--edition=2021",
                "--crate-type=lib",
                "--emit=metadata",
                "--crate-name=universal_optional_none",
                "--out-dir",
            ])
            .arg(&root)
            .arg(output.join("backend/models.rs"))
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "generated Rust did not compile: {}",
            String::from_utf8_lossy(&compile.stderr)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[derive(Clone, Copy)]
    enum ValidatorMode {
        Warning,
        Blocking,
        DowngradedError,
        Escape,
        Malformed,
    }

    struct FixtureValidator {
        mode: ValidatorMode,
    }

    impl crate::ExternalValidator for FixtureValidator {
        fn id(&self) -> &str {
            "fixture-validator"
        }

        fn version(&self) -> &str {
            "0.1.0"
        }

        fn validate(&self, request: &crate::ValidatorRequest) -> Result<serde_json::Value, String> {
            let path = request
                .files
                .first()
                .map(|file| file.path.clone())
                .unwrap_or_default();
            let diagnostics = match self.mode {
                ValidatorMode::Warning => vec![serde_json::json!({
                    "severity": "warning",
                    "code": "fixture-warning",
                    "path": path,
                    "message": "fixture warning"
                })],
                ValidatorMode::Blocking => vec![serde_json::json!({
                    "severity": "error",
                    "code": "fixture-error",
                    "path": path,
                    "message": "fixture error",
                    "blocks_publication": true
                })],
                ValidatorMode::DowngradedError => vec![serde_json::json!({
                    "severity": "error",
                    "code": "fixture-error",
                    "path": path,
                    "message": "fixture error that claims not to block",
                    "blocks_publication": false
                })],
                ValidatorMode::Escape => vec![serde_json::json!({
                    "severity": "error",
                    "code": "fixture-escape",
                    "path": "../escape.txt",
                    "message": "fixture escape"
                })],
                ValidatorMode::Malformed => {
                    return Ok(serde_json::json!({
                        "protocol_version": 1,
                        "plugin": {"id": "fixture-validator", "version": "0.1.0"},
                        "status": "not-a-status",
                        "diagnostics": []
                    }))
                }
            };
            Ok(serde_json::json!({
                "protocol_version": 1,
                "plugin": {"id": "fixture-validator", "version": "0.1.0"},
                "status": "passed",
                "diagnostics": diagnostics
            }))
        }
    }

    fn convert_with_validator(
        root: &std::path::Path,
        output: &std::path::Path,
        mode: ValidatorMode,
    ) -> Result<Envelope<ModuleConversionResult>, ApplicationError> {
        let source = root.join("source");
        fs::create_dir_all(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface Model { id: string; }\n",
        )
        .unwrap();
        let validator = FixtureValidator { mode };
        UniversalApplication.convert_typescript_module_for_spec_with_plugins(
            &source,
            &spec(),
            output,
            ModulePluginSet {
                frontend: None,
                backend: None,
                dependency_resolver: None,
                validator: Some(&validator),
                ..Default::default()
            },
        )
    }

    #[test]
    fn validator_warnings_are_recorded_and_output_is_published() {
        let root = temp_dir();
        let output = root.join("generated");
        let result = convert_with_validator(&root, &output, ValidatorMode::Warning).unwrap();
        assert_eq!(
            result.data.validator.as_deref(),
            Some("fixture-validator@0.1.0")
        );
        assert_eq!(result.data.validation_status, "passed");
        assert!(output.is_dir());
        let diagnostics = fs::read_to_string(output.join("diagnostics.json")).unwrap();
        assert!(diagnostics.contains("fixture-warning"), "{diagnostics}");
        let report = fs::read_to_string(output.join("universal-report.md")).unwrap();
        assert!(report.contains("## Validator"), "{report}");
        assert!(result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "fixture-warning"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn blocking_validator_prevents_publication_and_cleans_staging() {
        let root = temp_dir();
        let output = root.join("generated");
        let error = convert_with_validator(&root, &output, ValidatorMode::Blocking).unwrap_err();
        assert!(error.to_string().contains("blocked publication"), "{error}");
        assert!(!output.exists());
        assert!(fs::read_dir(&root).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".universal-module-staging-")
        }));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn validator_errors_cannot_be_downgraded_and_bad_responses_publish_nothing() {
        let root = temp_dir();

        let downgraded = root.join("downgraded");
        let error =
            convert_with_validator(&root, &downgraded, ValidatorMode::DowngradedError).unwrap_err();
        assert!(error.to_string().contains("blocked publication"), "{error}");
        assert!(!downgraded.exists());

        let escaped = root.join("escaped");
        let error = convert_with_validator(&root, &escaped, ValidatorMode::Escape).unwrap_err();
        assert!(
            matches!(error, ApplicationError::UnsafeOutput(_)),
            "{error}"
        );
        assert!(!escaped.exists());

        let malformed = root.join("malformed");
        let error =
            convert_with_validator(&root, &malformed, ValidatorMode::Malformed).unwrap_err();
        assert!(matches!(error, ApplicationError::Unsupported(_)), "{error}");
        assert!(!malformed.exists());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn project_inventory_classifies_files_and_reports_what_was_not_handled() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("models.ts"), SOURCE).unwrap();
        fs::write(
            source.join("main.ts"),
            "import { User } from \"./models\";\nexport function describe(user: User): string {\n  return user.name;\n}\n",
        )
        .unwrap();
        fs::write(
            source.join("app.test.ts"),
            "export function helper(value: number): number {\n  return value;\n}\n",
        )
        .unwrap();
        fs::create_dir_all(source.join("assets")).unwrap();
        fs::write(source.join("assets/logo.png"), [0u8, 1, 2]).unwrap();
        fs::write(source.join(".env"), "SECRET=value\n").unwrap();
        fs::write(
            source.join("package.json"),
            r#"{"name":"inventory-fixture","version":"1.0.0","dependencies":{"react":"^19.0.0"}}"#,
        )
        .unwrap();
        fs::write(
            source.join("package-lock.json"),
            r#"{"lockfileVersion":3,"packages":{"":{"name":"inventory-fixture","dependencies":{"react":"^19.0.0"}},"node_modules/react":{"version":"19.0.0","integrity":"sha512-react","license":"MIT"}}}"#,
        )
        .unwrap();
        fs::write(source.join("tsconfig.json"), "{}").unwrap();
        fs::write(source.join("README.md"), "docs").unwrap();
        fs::write(source.join("openapi.yaml"), "openapi: 3.0.0\n").unwrap();
        fs::write(source.join("run.sh"), "echo hi\n").unwrap();

        let output = root.join("generated");
        let result = UniversalApplication
            .convert_typescript_module_for_spec(&source, &spec(), &output)
            .unwrap();
        let inventory = &result.data.project_inventory;

        let source_file = inventory
            .files
            .iter()
            .find(|file| file.path == "models.ts")
            .unwrap();
        assert_eq!(source_file.disposition, FileDisposition::ConvertibleSource);
        assert!(source_file.handled);
        let asset = inventory
            .files
            .iter()
            .find(|file| file.path == "assets/logo.png")
            .unwrap();
        assert_eq!(asset.disposition, FileDisposition::CopyableResource);
        assert!(!asset.handled);
        let secret = inventory
            .files
            .iter()
            .find(|file| file.path == ".env")
            .unwrap();
        assert_eq!(secret.disposition, FileDisposition::ManualMigration);
        assert!(!secret.handled);
        assert!(inventory.test_files.contains(&"app.test.ts".to_string()));
        assert!(inventory
            .assets_and_resources
            .contains(&"assets/logo.png".to_string()));
        assert!(inventory
            .configuration_files
            .contains(&"package.json".to_string()));
        assert!(inventory
            .external_api_contracts
            .contains(&"openapi.yaml".to_string()));
        assert!(inventory
            .build_and_packaging_files
            .contains(&"package-lock.json".to_string()));

        // Module graph and dependency graph are modeled from the IR and manifests.
        assert!(inventory.module_graph.iter().any(|node| {
            node.module == "main.ts" && node.imports.contains(&"models.ts".to_string())
        }));
        assert!(inventory
            .dependency_graph
            .resolved
            .iter()
            .any(|dependency| {
                dependency.name == "react"
                    && dependency.resolved_version.as_deref() == Some("19.0.0")
                    && dependency.checksum.as_deref() == Some("sha512-react")
            }));
        assert!(inventory
            .framework_architecture
            .contains(&"React".to_string()));
        assert!(inventory
            .application_roles
            .contains(&"web-frontend".to_string()));

        // Honest reporting: what was not done is explicit, and never claimed as handled.
        for claim in [
            "secret files were not read",
            "asset/resource files were not copied",
            "configuration files were not rewritten",
            "runtime configuration and environment values were not migrated",
            "dependencies were not installed",
            "source lockfiles were not reused",
        ] {
            assert!(
                inventory
                    .not_handled
                    .iter()
                    .any(|entry| entry.contains(claim)),
                "missing non-claim `{claim}` in {:?}",
                inventory.not_handled
            );
        }
        assert!(!inventory
            .handled
            .iter()
            .any(|entry| entry.contains("secret") || entry.contains("asset")));

        // The full inventory is an artifact and is referenced by the manifest/report.
        assert!(output.join("project-inventory.json").is_file());
        let manifest = fs::read_to_string(output.join("universal.manifest.json")).unwrap();
        assert!(manifest.contains("project-inventory.json"));
        let report = fs::read_to_string(output.join("universal-report.md")).unwrap();
        assert!(report.contains("Not handled by this conversion"));
        assert!(report.contains("secret files were not read"));
        let diagnostics = fs::read_to_string(output.join("diagnostics.json")).unwrap();
        assert!(diagnostics.contains("project-resources-not-migrated"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn project_inventory_records_environment_references() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("config.ts"),
            "// Reads process.env.API_TOKEN at runtime.\nexport function echo(value: string): string {\n  return value;\n}\n",
        )
        .unwrap();
        fs::write(source.join(".env.example"), "API_TOKEN=\nDB_URL=\n").unwrap();
        let output = root.join("generated");
        let result = UniversalApplication
            .convert_typescript_module_for_spec(&source, &spec(), &output)
            .unwrap();
        let references = &result.data.project_inventory.environment_references;
        assert!(references.iter().any(|reference| {
            reference.name == "API_TOKEN"
                && reference.path == "config.ts"
                && reference.pattern == "process.env"
        }));
        assert!(references.iter().any(|reference| {
            reference.name == "DB_URL" && reference.pattern == "env-file-key"
        }));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ir_digest_is_stable_across_clones_and_detects_changes() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("models.ts"), SOURCE).unwrap();
        let sources = universal_project::read_typescript_sources(&source).unwrap();
        let ir = extract_typescript_semantic_ir(&sources).unwrap();
        let first = ir_digest(&ir).unwrap();
        assert_eq!(first, ir_digest(&ir.clone()).unwrap());
        let mut changed = ir.clone();
        changed.modules[0].declarations.pop();
        assert_ne!(first, ir_digest(&changed).unwrap());
        fs::remove_dir_all(root).unwrap();
    }

    /// Every file under `root` as sorted (relative path, bytes).
    fn read_output_tree(root: &std::path::Path) -> Vec<(String, Vec<u8>)> {
        fn walk(base: &std::path::Path, dir: &std::path::Path, files: &mut Vec<(String, Vec<u8>)>) {
            let mut entries = fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>();
            entries.sort();
            for path in entries {
                if path.is_dir() {
                    walk(base, &path, files);
                } else {
                    files.push((
                        path.strip_prefix(base)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/"),
                        fs::read(&path).unwrap(),
                    ));
                }
            }
        }
        let mut files = Vec::new();
        walk(root, root, &mut files);
        files.sort();
        files
    }

    #[test]
    fn output_cache_hit_is_byte_identical_to_a_clean_build() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        // Unique content keeps this test independent of entries other tests cached.
        fs::write(
            source.join("models.ts"),
            format!("{SOURCE}export function unique_marker_9f3(): number {{ return 903; }}\n"),
        )
        .unwrap();
        // A private on-disk root keeps the first conversion a real miss even
        // when a previous test run left entries in the shared cache.
        with_module_output_disk_root(root.join("disk-cache"), || {
            let first = UniversalApplication
                .convert_typescript_module_for_spec(&source, &spec(), &root.join("first"))
                .unwrap();
            let second = UniversalApplication
                .convert_typescript_module_for_spec(&source, &spec(), &root.join("second"))
                .unwrap();

            assert!(
                first.data.output_cache_status.contains("miss"),
                "{}",
                first.data.output_cache_status
            );
            assert!(
                second.data.output_cache_status.contains("hit"),
                "{}",
                second.data.output_cache_status
            );
            assert_eq!(second.data.ir_cache_status, "hit");
            assert_eq!(
                first.data.output_fingerprint,
                second.data.output_fingerprint
            );
            assert_eq!(
                read_output_tree(&root.join("first")),
                read_output_tree(&root.join("second")),
                "a cache hit must publish exactly the clean-build bytes"
            );
        });
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn per_file_cache_invalidates_changed_module_and_dependents_only() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("b.ts"),
            "export interface B { value: string; }\n",
        )
        .unwrap();
        fs::write(
            source.join("a.ts"),
            "import { B } from \"./b\";\nexport interface A { b: B; }\n",
        )
        .unwrap();
        fs::write(
            source.join("c.ts"),
            "export interface C { count: number; }\n",
        )
        .unwrap();
        let python_spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "per-file-incremental-app".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "python".to_string(),
                    framework: Some("dataclasses".to_string()),
                    platform: Some("server".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };
        with_module_output_disk_root(root.join("disk-cache"), || {
            let first = UniversalApplication
                .convert_typescript_module_for_spec(&source, &python_spec, &root.join("first"))
                .unwrap();
            assert!(
                first.data.output_cache_status.contains("miss"),
                "{}",
                first.data.output_cache_status
            );
            let second = UniversalApplication
                .convert_typescript_module_for_spec(&source, &python_spec, &root.join("second"))
                .unwrap();
            assert!(
                second.data.output_cache_status.contains("hit"),
                "{}",
                second.data.output_cache_status
            );

            // Changing b.ts must invalidate b.ts itself and its dependent a.ts,
            // while the unrelated c.ts file stays reusable.
            fs::write(
                source.join("b.ts"),
                "export interface B { value: string; extra: number; }\n",
            )
            .unwrap();
            let third = UniversalApplication
                .convert_typescript_module_for_spec(&source, &python_spec, &root.join("third"))
                .unwrap();
            let statuses = third.data.output_cache_files.join("\n");
            assert!(statuses.contains("b.py:miss"), "{statuses}");
            assert!(statuses.contains("a.py:miss"), "{statuses}");
            assert!(statuses.contains("c.py:hit"), "{statuses}");
            assert!(
                third.data.output_cache_status.contains("partial"),
                "{}",
                third.data.output_cache_status
            );

            // A partially reused run must publish exactly the clean-build bytes.
            crate::clear_in_memory_caches();
            fs::remove_dir_all(root.join("disk-cache")).unwrap();
            let clean = UniversalApplication
                .convert_typescript_module_for_spec(&source, &python_spec, &root.join("clean"))
                .unwrap();
            assert_eq!(
                third.data.output_fingerprint, clean.data.output_fingerprint,
                "incremental output must match a clean build"
            );
            assert_eq!(
                read_output_tree(&root.join("third")),
                read_output_tree(&root.join("clean"))
            );
        });
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn corrupted_module_file_cache_entries_are_never_reused() {
        let root = temp_dir();
        with_module_output_disk_root(root.clone(), || {
            let key = format!("file-key-{}", std::process::id());
            module_file_cache_store(
                key.clone(),
                "backend/a.py".to_string(),
                "value = 1\n".to_string(),
            );
            assert_eq!(
                module_file_cache_lookup(&key, "backend/a.py"),
                Some("value = 1\n".to_string())
            );
            // A path mismatch is refused even when the payload is intact.
            let path_key = format!("{key}-path");
            module_file_cache_store(
                path_key.clone(),
                "backend/x.py".to_string(),
                "x = 1\n".to_string(),
            );
            assert_eq!(module_file_cache_lookup(&path_key, "backend/y.py"), None);

            // Tampering the in-memory copy falls back to the verified disk copy.
            {
                let mut entries = module_file_cache().lock().unwrap();
                let entry = entries
                    .iter_mut()
                    .find(|entry| entry.key == key)
                    .expect("stored memory entry");
                entry.contents = "value = 2\n".to_string();
            }
            assert_eq!(
                module_file_cache_lookup(&key, "backend/a.py"),
                Some("value = 1\n".to_string())
            );

            // Tampering both levels discards the entry instead of reusing it.
            let path = module_file_disk_entry_path(&key).unwrap();
            let mut stored: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            stored["contents"] = serde_json::json!("value = 3\n");
            fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
            module_file_cache().lock().unwrap().clear();
            assert_eq!(module_file_cache_lookup(&key, "backend/a.py"), None);
            assert!(!path.exists(), "a corrupt entry must be deleted");
        });
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn corrupted_output_cache_entries_are_never_reused() {
        let root = temp_dir();
        with_module_output_disk_root(root.clone(), || {
            let cache = Mutex::new(VecDeque::new());
            let counters = crate::CacheCounters::new();
            let files = vec![GeneratedFile {
                relative_path: "backend/models.py".to_string(),
                contents: "value = 1\n".to_string(),
            }];
            module_output_cache_store(
                &cache,
                &counters,
                "key".to_string(),
                "ir".to_string(),
                files.clone(),
            );
            // The disk level serves a fresh process even when memory is empty.
            let cold_cache = Mutex::new(VecDeque::new());
            assert_eq!(
                module_output_cache_lookup(&cold_cache, &counters, "key", "ir"),
                Some(files.clone())
            );
            assert_eq!(
                module_output_cache_lookup(&cache, &counters, "key", "ir"),
                Some(files.clone())
            );
            assert_eq!(
                crate::CacheCounters::value(&counters.hits),
                1,
                "a memory hit is counted on the in-memory level"
            );
            assert!(
                crate::CacheCounters::value(&MODULE_OUTPUT_DISK_COUNTERS.hits) >= 1,
                "the disk hit is counted on the persistent level"
            );

            cache.lock().unwrap()[0].files[0].contents = "value = 2\n".to_string();
            // The tampered memory entry is discarded; the verified disk copy is
            // returned instead of the corrupted contents.
            assert_eq!(
                module_output_cache_lookup(&cache, &counters, "key", "ir"),
                Some(files.clone())
            );
            assert!(crate::CacheCounters::value(&counters.corrupted) >= 1);

            // Corrupting the disk entry as well makes the lookup fail.
            let entry = module_output_disk_entry_path("key").unwrap();
            let mut stored: serde_json::Value =
                serde_json::from_slice(&fs::read(&entry).unwrap()).unwrap();
            stored["files"][0]["contents"] = serde_json::json!("value = 3\n");
            fs::write(&entry, serde_json::to_vec(&stored).unwrap()).unwrap();
            cache.lock().unwrap().clear();
            assert_eq!(
                module_output_cache_lookup(&cache, &counters, "key", "ir"),
                None
            );
            assert!(!entry.exists(), "a corrupt entry must be deleted");

            // A mismatched IR digest is refused even with an intact file payload.
            module_output_cache_store(
                &cache,
                &counters,
                "key2".to_string(),
                "ir-a".to_string(),
                files.clone(),
            );
            assert_eq!(
                module_output_cache_lookup(&cache, &counters, "key2", "ir-a"),
                Some(files.clone())
            );
            assert_eq!(
                module_output_cache_lookup(&cache, &counters, "key2", "ir-b"),
                None
            );
        });
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn module_output_disk_schema_migrates_stale_entries_and_bypasses_future_ones() {
        let root = temp_dir();
        with_module_output_disk_root(root.clone(), || {
            // Missing marker: initialized, existing entries are kept (each one
            // validates itself before reuse).
            fs::create_dir_all(module_output_disk_entries_root().unwrap()).unwrap();
            fs::write(
                module_output_disk_entries_root()
                    .unwrap()
                    .join("entry.json"),
                "{}",
            )
            .unwrap();
            assert!(migrate_module_output_disk_schema());
            assert_eq!(module_output_disk_schema_status(), "current");
            assert!(module_output_disk_entries_root()
                .unwrap()
                .join("entry.json")
                .exists());

            // Stale marker: entries are discarded and the marker is rewritten.
            fs::write(
                module_output_disk_schema_path().unwrap(),
                serde_json::json!({ "schema_version": 0 }).to_string(),
            )
            .unwrap();
            assert_eq!(module_output_disk_schema_status(), "stale");
            assert!(migrate_module_output_disk_schema());
            assert_eq!(module_output_disk_schema_status(), "current");
            assert!(!module_output_disk_entries_root()
                .unwrap()
                .join("entry.json")
                .exists());

            // Future marker: the cache bypasses itself instead of guessing.
            fs::write(
                module_output_disk_schema_path().unwrap(),
                serde_json::json!({ "schema_version": 999 }).to_string(),
            )
            .unwrap();
            assert_eq!(module_output_disk_schema_status(), "future");
            assert!(!migrate_module_output_disk_schema());
        });
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn output_cache_is_bounded_and_evicts_oldest_entries() {
        let root = temp_dir();
        with_module_output_disk_root(root.clone(), || {
            let cache = Mutex::new(VecDeque::new());
            let counters = crate::CacheCounters::new();
            for index in 0..(MAX_MODULE_OUTPUT_CACHE_ENTRIES + 2) {
                module_output_cache_store(
                    &cache,
                    &counters,
                    format!("key-{index}"),
                    "ir".to_string(),
                    vec![GeneratedFile {
                        relative_path: "backend/m.py".to_string(),
                        contents: format!("value = {index}\n"),
                    }],
                );
            }
            assert_eq!(
                cache.lock().unwrap().len(),
                MAX_MODULE_OUTPUT_CACHE_ENTRIES,
                "the entry cap must be enforced"
            );
            assert!(crate::CacheCounters::value(&counters.evicted) >= 2);
            assert!(
                cache
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|entry| entry.key != "key-0"),
                "the oldest entry must have been evicted from memory"
            );
            // The evicted entry is still served by the persistent level.
            assert!(module_output_cache_lookup(&cache, &counters, "key-0", "ir").is_some());
            assert!(module_output_cache_lookup(
                &cache,
                &counters,
                &format!("key-{}", MAX_MODULE_OUTPUT_CACHE_ENTRIES + 1),
                "ir"
            )
            .is_some());
            assert!(
                scan_module_output_disk_entries(&module_output_disk_entries_root().unwrap()).len()
                    <= MAX_MODULE_OUTPUT_DISK_ENTRIES
            );
        });
        fs::remove_dir_all(root).unwrap();
    }

    struct FixtureFrontend {
        bundle_digest: &'static str,
    }

    impl ExternalFrontend for FixtureFrontend {
        fn id(&self) -> &str {
            "fixture-frontend"
        }

        fn version(&self) -> Option<&str> {
            Some("0.1.0")
        }

        fn bundle_digest(&self) -> Option<&str> {
            Some(self.bundle_digest)
        }

        fn parse(&self, sources: &[(String, Vec<u8>)]) -> Result<SemanticIr, String> {
            extract_typescript_semantic_ir(sources).map_err(|error| error.to_string())
        }
    }

    #[test]
    fn config_fingerprint_changes_when_the_plugin_bundle_changes() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface Model { id: string; }\n",
        )
        .unwrap();
        let convert = |digest: &'static str, output: &std::path::Path| {
            let frontend = FixtureFrontend {
                bundle_digest: digest,
            };
            UniversalApplication
                .convert_typescript_module_for_spec_with_plugins(
                    &source,
                    &spec(),
                    output,
                    ModulePluginSet {
                        frontend: Some(&frontend),
                        ..Default::default()
                    },
                )
                .unwrap()
        };
        let first = convert(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            &root.join("first"),
        );
        let second = convert(
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            &root.join("second"),
        );

        assert_ne!(
            first.data.config_fingerprint, second.data.config_fingerprint,
            "the plugin bundle digest must be part of the config fingerprint"
        );
        // Generated module content does not depend on which bundle produced the same IR.
        assert_eq!(
            fs::read(root.join("first").join("backend/models.py")).unwrap(),
            fs::read(root.join("second").join("backend/models.py")).unwrap()
        );
        let manifest =
            fs::read_to_string(root.join("first").join("universal.manifest.json")).unwrap();
        assert!(manifest.contains("aaaaaaaaaaaaaaaa"), "{manifest}");
        let report = fs::read_to_string(root.join("first").join("universal-report.md")).unwrap();
        assert!(report.contains("## Plugins"), "{report}");
        assert!(report.contains("fixture-frontend@0.1.0"), "{report}");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rust_module_target_emits_a_deterministic_cargo_manifest() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface Model { id: string; }\n",
        )
        .unwrap();
        let rust_spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "My Module App".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "rust".to_string(),
                    framework: Some("module".to_string()),
                    platform: Some("library".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };
        let output = root.join("generated");
        UniversalApplication
            .convert_typescript_module_for_spec(&source, &rust_spec, &output)
            .unwrap();

        let manifest = fs::read_to_string(output.join("backend/Cargo.toml")).unwrap();
        assert_eq!(
            manifest,
            "[package]\nname = \"my-module-app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"lib.rs\"\n\n[dependencies]\n"
        );
        assert_eq!(cargo_package_name("My Module App"), "my-module-app");
        assert_eq!(cargo_package_name("my_module.app"), "my-module-app");
        assert_eq!(cargo_package_name("9lives"), "m-9lives");
        assert_eq!(cargo_package_name("---"), "universal-module");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn python_float_division_by_zero_is_checked_in_rust() {
        let root = temp_dir();
        let rust_spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "float-division".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "rust".to_string(),
                    framework: Some("module".to_string()),
                    platform: Some("library".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };

        let python_source = root.join("python-source");
        fs::create_dir(&python_source).unwrap();
        fs::write(
            python_source.join("calc.py"),
            "def ratio(a: float, b: float) -> float:\n    return a / b\n",
        )
        .unwrap();
        let python_output = root.join("python-generated");
        UniversalApplication
            .convert_typescript_module_for_spec(&python_source, &rust_spec, &python_output)
            .unwrap();
        let generated = fs::read_to_string(python_output.join("backend/calc.rs")).unwrap();
        assert!(generated.contains("numeric::div_float"), "{generated}");

        fs::write(
            root.join("check.rs"),
            "#[path = \"python-generated/backend/calc.rs\"]\nmod calc;\nfn main() {\n    assert_eq!(calc::ratio(1.0, 2.0), 0.5);\n    let _ = calc::ratio(1.0, 0.0);\n}\n",
        )
        .unwrap();
        let executable = root.join("check.exe");
        let compile = std::process::Command::new("rustc")
            .args(["--edition=2021", "-o"])
            .arg(&executable)
            .arg(root.join("check.rs"))
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "generated Rust did not compile: {}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let run = std::process::Command::new(&executable).output().unwrap();
        assert!(!run.status.success(), "zero divisor must fail loudly");
        assert!(
            String::from_utf8_lossy(&run.stderr).contains("float division by zero"),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );

        // TypeScript division by zero is infinity, which Rust reproduces exactly,
        // so the TypeScript source keeps plain float division.
        let typescript_source = root.join("typescript-source");
        fs::create_dir(&typescript_source).unwrap();
        fs::write(
            typescript_source.join("models.ts"),
            "export function ratio(a: number, b: number): number { return a / b; }\n",
        )
        .unwrap();
        let typescript_output = root.join("typescript-generated");
        UniversalApplication
            .convert_typescript_module_for_spec(&typescript_source, &rust_spec, &typescript_output)
            .unwrap();
        let generated = fs::read_to_string(typescript_output.join("backend/models.rs")).unwrap();
        assert!(!generated.contains("numeric::div_float"), "{generated}");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rust_generic_interface_renders_a_generic_trait_with_an_inferred_impl() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("m.ts"),
            "export interface Sized<T> {\n  identity(value: T): T;\n}\n\nexport class SizedText implements Sized {\n  identity(value: string): string {\n    return value;\n  }\n}\n\nexport function sized_text(s: string): string {\n  const sized: SizedText = new SizedText();\n  return sized.identity(s);\n}\n",
        )
        .unwrap();
        let rust_spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "generic-interface".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "rust".to_string(),
                    framework: Some("module".to_string()),
                    platform: Some("library".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };
        let output = root.join("generated");
        UniversalApplication
            .convert_typescript_module_for_spec(&source, &rust_spec, &output)
            .unwrap();
        let generated = fs::read_to_string(output.join("backend/m.rs")).unwrap();
        assert!(generated.contains("pub trait Sized<T>"), "{generated}");
        assert!(
            generated.contains("impl Sized<String> for SizedText"),
            "{generated}"
        );

        // Behavior evidence: the generated trait, impl and callers compile and
        // the converted function returns what the TypeScript source returns.
        fs::write(
            root.join("check.rs"),
            "#[path = \"generated/backend/m.rs\"]\nmod m;\nfn main() {\n    assert_eq!(m::sized_text(\"hello\".to_string()), \"hello\");\n    assert_eq!(m::sized_text(String::new()), \"\");\n}\n",
        )
        .unwrap();
        let executable = root.join("check.exe");
        let compile = std::process::Command::new("rustc")
            .args(["--edition=2021", "-A", "warnings", "-o"])
            .arg(&executable)
            .arg(root.join("check.rs"))
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "generated Rust did not compile: {}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let run = std::process::Command::new(&executable).output().unwrap();
        assert!(
            run.status.success(),
            "generated Rust failed: {}",
            String::from_utf8_lossy(&run.stderr)
        );

        fs::remove_dir_all(root).unwrap();
    }
}
