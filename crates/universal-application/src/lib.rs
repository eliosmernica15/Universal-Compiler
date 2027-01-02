use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use universal_config::validate_and_parse;
use universal_core::{
    ArchitectureSpec, CompilerPlan, Declaration, DeclarationKind, Diagnostic, Envelope, Field,
    IrNode, LayeredIr, PlanOperation, PluginManifest, PrimitiveType, ProjectAnalysis, SemanticIr,
    SemanticIrMetadata, SemanticModule, Severity, SourceSpan, SyntaxParseReport, TypeDeclaration,
    TypeDefinition, TypeRef, TypeRefKind, TypeScriptDto, SCHEMA_VERSION,
    SEMANTIC_IR_SCHEMA_VERSION, SEMANTIC_IR_VERSION,
};
use universal_plugin_api::{
    validate_generated_files, validate_manifest, validate_project_snapshot, GeneratedFile,
    LanguageFrontend, Plugin, PluginError, PluginKind, PluginManifest as ApiPluginManifest,
    PluginTrust, ProjectSnapshot, TargetBackend, PLUGIN_API_VERSION,
};
use universal_project::{
    analyze_project, extract_typescript_dtos, extract_typescript_dtos_from_sources,
    extract_typescript_semantic_ir, file_fingerprint, parse_typescript_syntax,
};

pub use compatibility::{
    compatibility_matrix, output_target_id, pair_is_tested, preflight_decision,
};
mod compatibility;
mod go_backend;
mod module_conversion;
mod move_check;
pub use module_conversion::{
    is_module_spec, module_file_disk_entries, module_file_disk_snapshot,
    module_output_disk_entries, module_output_disk_snapshot, module_targets, ExternalBackend,
    ExternalFrontend, ModuleConversionResult, ModuleOutputDiskEntryInfo, ModuleOutputDiskSnapshot,
    ModulePluginSet, ModuleTarget, PluginBundleIdentity,
};

mod dependency_mapping;
pub use dependency_mapping::{
    map_dependencies, merge_dependency_mappings, sort_dependency_mappings, DependencyMapping,
    BUILTIN_MAPPING_PROVENANCE,
};

mod dependency_resolver;
pub use dependency_resolver::{
    infer_source_ecosystem, resolve_project_dependencies, target_ecosystem, target_ecosystems,
    validate_dependency_resolution, DependencyResolutionReport, DependencyResolutionRequest,
    ExternalDependencyResolver, SourceDependency, DEPENDENCY_RESOLVER_PROTOCOL_VERSION,
    MAX_RESOLVER_DEPENDENCIES, MAX_RESOLVER_MAPPINGS,
};

mod validator;
pub use validator::{
    run_staged_validation, validate_validator_response, ExternalValidator, ValidatorFile,
    ValidatorFinding, ValidatorReport, ValidatorRequest, MAX_VALIDATOR_DIAGNOSTICS,
    MAX_VALIDATOR_FILES, VALIDATOR_PROTOCOL_VERSION,
};

mod transactions;
pub use transactions::{RecoveryRecord, RecoveryReport, TransactionJournal, RECOVERY_CONFIRMATION};

const MAX_HISTORY_SCAN_ENTRIES: usize = 100_000;
const MAX_HISTORY_DEPTH: usize = 64;
const MAX_HISTORY_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_HISTORY_MANIFESTS: usize = 10_000;
const MAX_HISTORY_TOTAL_MANIFEST_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DTO_CACHE_ENTRIES: usize = 64;
const MAX_DTO_CACHE_BYTES: usize = 16 * 1024 * 1024;
const MAX_GENERATED_CACHE_ENTRIES: usize = 64;
const MAX_GENERATED_CACHE_BYTES: usize = 16 * 1024 * 1024;
const MAX_PLAN_CACHE_ENTRIES: usize = 256;
const MAX_PLAN_CACHE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PLAN_CACHE_SCAN_ENTRIES: usize = 10_000;
/// In-memory cache key layout. Bump when the material mixed into a key changes.
const CACHE_KEY_SCHEMA_VERSION: u32 = 1;
/// Persistent plan-cache layout stored next to the entries.
const PLAN_CACHE_SCHEMA_VERSION: u32 = 1;

#[derive(Default)]
pub(crate) struct CacheCounters {
    pub(crate) hits: AtomicU64,
    pub(crate) misses: AtomicU64,
    pub(crate) bypassed: AtomicU64,
    pub(crate) evicted: AtomicU64,
    pub(crate) corrupted: AtomicU64,
}

impl CacheCounters {
    pub(crate) const fn new() -> Self {
        Self {
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
            bypassed: AtomicU64::new(0),
            evicted: AtomicU64::new(0),
            corrupted: AtomicU64::new(0),
        }
    }

    pub(crate) fn record(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn value(counter: &AtomicU64) -> u64 {
        counter.load(Ordering::Relaxed)
    }
}

static DTO_EXTRACTION_COUNTERS: CacheCounters = CacheCounters::new();
static DTO_GENERATION_COUNTERS: CacheCounters = CacheCounters::new();
static PLAN_CACHE_COUNTERS: CacheCounters = CacheCounters::new();

/// Versions and environment identity mixed into every cache key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CacheEnvironment {
    pub key_schema_version: u32,
    pub compiler_version: &'static str,
    pub ir_schema_version: u32,
    pub ir_version: &'static str,
    pub plugin_api_version: u32,
    pub host_os: &'static str,
    pub host_arch: &'static str,
    pub plan_cache_schema_version: u32,
}

pub fn cache_environment() -> CacheEnvironment {
    CacheEnvironment {
        key_schema_version: CACHE_KEY_SCHEMA_VERSION,
        compiler_version: env!("CARGO_PKG_VERSION"),
        ir_schema_version: SEMANTIC_IR_SCHEMA_VERSION,
        ir_version: SEMANTIC_IR_VERSION,
        plugin_api_version: PLUGIN_API_VERSION,
        host_os: std::env::consts::OS,
        host_arch: std::env::consts::ARCH,
        plan_cache_schema_version: PLAN_CACHE_SCHEMA_VERSION,
    }
}

/// One in-memory or persistent cache, as reported to users and tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CacheSnapshot {
    pub name: String,
    pub persistent: bool,
    pub entries: usize,
    pub bytes: usize,
    pub max_entries: usize,
    pub max_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub bypassed: u64,
    pub evicted: u64,
    pub corrupted: u64,
    pub schema_version: u32,
}

/// One entry of the persistent plan cache.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanCacheEntryInfo {
    pub plan_id: String,
    pub bytes: u64,
    pub modified_unix_seconds: u64,
}

/// State of the persistent plan cache on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanCacheSnapshot {
    pub root: String,
    pub schema_version: u32,
    pub schema_status: String,
    pub entries: usize,
    pub bytes: u64,
    pub max_entries: usize,
    pub max_bytes: u64,
}

/// Every cache in the process plus the persistent plan cache.
pub fn cache_snapshots() -> Vec<CacheSnapshot> {
    let mut snapshots = Vec::new();
    if let Some(cache) = DTO_EXTRACTION_CACHE.get() {
        let entries = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshots.push(CacheSnapshot {
            name: "typescript-dto-extraction".to_string(),
            persistent: false,
            entries: entries.len(),
            bytes: entries.iter().map(|entry| entry.serialized_size).sum(),
            max_entries: MAX_DTO_CACHE_ENTRIES,
            max_bytes: MAX_DTO_CACHE_BYTES,
            hits: CacheCounters::value(&DTO_EXTRACTION_COUNTERS.hits),
            misses: CacheCounters::value(&DTO_EXTRACTION_COUNTERS.misses),
            bypassed: CacheCounters::value(&DTO_EXTRACTION_COUNTERS.bypassed),
            evicted: CacheCounters::value(&DTO_EXTRACTION_COUNTERS.evicted),
            corrupted: CacheCounters::value(&DTO_EXTRACTION_COUNTERS.corrupted),
            schema_version: CACHE_KEY_SCHEMA_VERSION,
        });
    }
    if let Some(cache) = DTO_GENERATION_CACHE.get() {
        let entries = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshots.push(CacheSnapshot {
            name: "typescript-dto-generation".to_string(),
            persistent: false,
            entries: entries.len(),
            bytes: entries.iter().map(|entry| entry.serialized_size).sum(),
            max_entries: MAX_GENERATED_CACHE_ENTRIES,
            max_bytes: MAX_GENERATED_CACHE_BYTES,
            hits: CacheCounters::value(&DTO_GENERATION_COUNTERS.hits),
            misses: CacheCounters::value(&DTO_GENERATION_COUNTERS.misses),
            bypassed: CacheCounters::value(&DTO_GENERATION_COUNTERS.bypassed),
            evicted: CacheCounters::value(&DTO_GENERATION_COUNTERS.evicted),
            corrupted: CacheCounters::value(&DTO_GENERATION_COUNTERS.corrupted),
            schema_version: CACHE_KEY_SCHEMA_VERSION,
        });
    }
    snapshots.extend(crate::module_conversion::module_cache_snapshots());
    let plan = plan_cache_snapshot();
    snapshots.push(CacheSnapshot {
        name: "plan".to_string(),
        persistent: true,
        entries: plan.entries,
        bytes: plan.bytes.min(usize::MAX as u64) as usize,
        max_entries: plan.max_entries,
        max_bytes: plan.max_bytes as usize,
        hits: CacheCounters::value(&PLAN_CACHE_COUNTERS.hits),
        misses: CacheCounters::value(&PLAN_CACHE_COUNTERS.misses),
        bypassed: CacheCounters::value(&PLAN_CACHE_COUNTERS.bypassed),
        evicted: CacheCounters::value(&PLAN_CACHE_COUNTERS.evicted),
        corrupted: CacheCounters::value(&PLAN_CACHE_COUNTERS.corrupted),
        schema_version: plan.schema_version,
    });
    snapshots
}

/// Drops every in-memory cache entry. Returns the number of entries removed.
/// The caches are performance-only: a cleared cache must change no output.
pub fn clear_in_memory_caches() -> usize {
    let mut removed = 0;
    if let Some(cache) = DTO_EXTRACTION_CACHE.get() {
        let mut entries = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        removed += entries.len();
        entries.clear();
    }
    if let Some(cache) = DTO_GENERATION_CACHE.get() {
        let mut entries = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        removed += entries.len();
        entries.clear();
    }
    removed += crate::module_conversion::clear_module_caches();
    removed
}

fn cache_key(domain: &str, parts: &[(&str, &str)]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"universal-cache-key");
    hasher.update(CACHE_KEY_SCHEMA_VERSION.to_be_bytes());
    // Compiler version.
    hasher.update(env!("CARGO_PKG_VERSION").as_bytes());
    // IR schema and IR version.
    hasher.update(SEMANTIC_IR_SCHEMA_VERSION.to_be_bytes());
    hasher.update(SEMANTIC_IR_VERSION.as_bytes());
    // Plugin API version.
    hasher.update(PLUGIN_API_VERSION.to_be_bytes());
    // Environment identity. Output is expected to be host-independent, but
    // including it means a cache is never shared across platforms by accident.
    hasher.update(std::env::consts::OS.as_bytes());
    hasher.update(std::env::consts::ARCH.as_bytes());
    hasher.update(domain.as_bytes());
    for (name, value) in parts {
        hasher.update([0]);
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(value.as_bytes());
    }
    hex::encode(hasher.finalize())
}

pub(crate) fn generated_files_digest(files: &[GeneratedFile]) -> String {
    let mut hasher = Sha256::new();
    for file in files {
        hasher.update(file.relative_path.as_bytes());
        hasher.update([0]);
        hasher.update((file.contents.len() as u64).to_le_bytes());
        hasher.update(file.contents.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Name of the persistent cache directory inside the platform temporary
/// directory.
const PERSISTENT_CACHE_DIRECTORY: &str = ".universal-cache";

/// Path the persistent caches would use, whether or not it is trusted.
fn plan_cache_candidate() -> PathBuf {
    std::env::temp_dir().join(PERSISTENT_CACHE_DIRECTORY)
}

/// Root of the persistent caches (plan, module output and per-file entries),
/// or `None` when the shared directory cannot be trusted.
///
/// The directory lives under the platform temporary directory so that every
/// process of the same user reuses the same entries, but it is used only when
/// it is a real directory private to this user: no symlink or junction, no
/// group/other access, and writable by this process. A local attacker who
/// pre-creates the path makes the persistent caches unavailable instead of
/// having their content trusted.
pub fn persistent_cache_root() -> Option<PathBuf> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = plan_cache_candidate();
        prepare_private_cache_directory(&root).then_some(root)
    })
    .clone()
}

/// Validates the shared cache directory, creating it when absent.
///
/// Returns false when the path is a link (or any non-directory), is accessible
/// by other users, or is not writable by this process, in which case callers
/// must bypass the persistent caches instead of reading or writing there.
fn prepare_private_cache_directory(root: &Path) -> bool {
    // `symlink_metadata` never follows the final component: a link planted at
    // the cache root is seen as a link, not as its target.
    match fs::symlink_metadata(root) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return false;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // `create_dir`, not `create_dir_all`: the temporary directory is
            // the only parent and must already exist. On Unix the directory is
            // created private from the start.
            #[cfg(unix)]
            let created = {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new().mode(0o700).create(root)
            };
            #[cfg(not(unix))]
            let created = fs::create_dir(root);
            if created.is_err() {
                return false;
            }
        }
        Err(_) => return false,
    }
    let Ok(metadata) = fs::symlink_metadata(root) else {
        return false;
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Tightening to 0700 succeeds only for the owner (or root), so this
        // also refuses a directory another user created.
        if metadata.permissions().mode() & 0o077 != 0
            && fs::set_permissions(root, fs::Permissions::from_mode(0o700)).is_err()
        {
            return false;
        }
        let Ok(metadata) = fs::symlink_metadata(root) else {
            return false;
        };
        if metadata.permissions().mode() & 0o077 != 0 {
            return false;
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        // A junction is a directory reparse point and is not reported as a
        // symlink, so check the attribute directly. Only the final component
        // matters: the cache root itself must not be redirected. A canonical
        // path comparison would also reject legitimate short names or a
        // junctioned parent (e.g. on CI machines).
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    // Ownership probe: a directory owned by another user refuses the write
    // even when its mode claims otherwise, so this distinguishes "ours" from
    // "pre-created by someone else" without needing the current uid.
    let probe = root.join(format!(
        ".ownership-probe-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Writes cache metadata atomically without following a link at the
/// destination: the bytes go to a fresh `create_new` temporary file in the
/// same directory and are renamed over the destination. A symlink planted at
/// the destination is replaced, never followed.
pub(crate) fn write_cache_file_atomically(destination: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = destination.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "cache metadata path has no parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temporary = parent.join(format!(".cache-write-{}-{nonce}.tmp", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        match fs::rename(&temporary, destination) {
            Ok(()) => Ok(()),
            #[cfg(windows)]
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                fs::remove_file(destination)?;
                fs::rename(&temporary, destination)
            }
            Err(error) => Err(error),
        }
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn plan_cache_root() -> Option<PathBuf> {
    persistent_cache_root()
}

fn plan_cache_entries_root() -> Option<PathBuf> {
    plan_cache_root().map(|root| root.join("v1"))
}

fn plan_cache_schema_path(root: &Path) -> PathBuf {
    root.join("schema.json")
}

fn unix_modified_seconds(metadata: &fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_secs())
}

/// Bounded scan of plan-cache entries: `(plan directory, plan.json bytes, modified seconds)`.
fn scan_plan_cache_entries(entries_root: &Path) -> Vec<(PathBuf, u64, u64)> {
    let mut entries = Vec::new();
    let Ok(directory) = fs::read_dir(entries_root) else {
        return entries;
    };
    for entry in directory.flatten().take(MAX_PLAN_CACHE_SCAN_ENTRIES) {
        if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            continue;
        }
        let plan_file = entry.path().join("plan.json");
        let Ok(metadata) = fs::metadata(&plan_file) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        entries.push((
            entry.path(),
            metadata.len(),
            unix_modified_seconds(&metadata),
        ));
    }
    entries.sort_by(|left, right| {
        left.2
            .cmp(&right.2)
            .then_with(|| left.0.file_name().cmp(&right.0.file_name()))
    });
    entries
}

fn plan_cache_schema_status(root: &Path) -> String {
    let path = plan_cache_schema_path(root);
    match fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<serde_json::Value>(&bytes) {
            Ok(value) => match value
                .get("schema_version")
                .and_then(serde_json::Value::as_u64)
            {
                Some(version) if version == u64::from(PLAN_CACHE_SCHEMA_VERSION) => {
                    "current".to_string()
                }
                Some(version) if version < u64::from(PLAN_CACHE_SCHEMA_VERSION) => {
                    "stale".to_string()
                }
                Some(_) => "future".to_string(),
                None => "unreadable".to_string(),
            },
            Err(_) => "unreadable".to_string(),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "missing".to_string(),
        Err(_) => "unreadable".to_string(),
    }
}

/// Reads the plan-cache schema marker. A missing marker keeps existing entries
/// (each entry is validated against the current plan before reuse) and writes
/// the current version. Older markers discard the entries; newer markers make
/// the caller bypass the cache rather than guessing.
fn migrate_plan_cache_schema(root: &Path) -> String {
    let status = plan_cache_schema_status(root);
    match status.as_str() {
        "current" | "future" | "unreadable" => status,
        "missing" => {
            let _ = write_plan_cache_schema(root);
            "initialized".to_string()
        }
        _ => {
            let _ = fs::remove_dir_all(root.join("v1"));
            let _ = write_plan_cache_schema(root);
            "migrated".to_string()
        }
    }
}

fn write_plan_cache_schema(root: &Path) -> std::io::Result<()> {
    fs::create_dir_all(root)?;
    let bytes = serde_json::to_vec_pretty(&serde_json::json!({
        "schema_version": PLAN_CACHE_SCHEMA_VERSION,
        "description": "UNIVERSAL persistent plan cache schema"
    }))
    .map_err(std::io::Error::other)?;
    write_cache_file_atomically(&plan_cache_schema_path(root), &bytes)
}

fn write_plan_cache_entry(cache_root: &Path, value: &serde_json::Value) -> std::io::Result<()> {
    fs::create_dir_all(cache_root)?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temporary = cache_root.join(format!("plan.json.tmp-{}-{nonce}", std::process::id()));
    let bytes = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    let destination = cache_root.join("plan.json");
    let result = match fs::rename(&temporary, &destination) {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            fs::remove_file(&destination)?;
            fs::rename(&temporary, &destination)
        }
        Err(error) => Err(error),
    };
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn enforce_plan_cache_bounds(entries_root: &Path, max_entries: usize, max_bytes: u64) -> usize {
    let mut entries = scan_plan_cache_entries(entries_root);
    let mut total_bytes = entries.iter().map(|entry| entry.1).sum::<u64>();
    let mut removed = 0;
    while entries.len() > max_entries || total_bytes > max_bytes {
        let Some((path, bytes, _)) = entries.first().cloned() else {
            break;
        };
        if fs::remove_dir_all(&path).is_ok() {
            removed += 1;
            total_bytes = total_bytes.saturating_sub(bytes);
        }
        entries.remove(0);
    }
    removed
}

/// Current state of the persistent plan cache.
pub fn plan_cache_snapshot() -> PlanCacheSnapshot {
    match plan_cache_root() {
        Some(root) => plan_cache_snapshot_at(&root),
        None => PlanCacheSnapshot {
            root: plan_cache_candidate().to_string_lossy().into_owned(),
            schema_version: PLAN_CACHE_SCHEMA_VERSION,
            schema_status: "unavailable".to_string(),
            entries: 0,
            bytes: 0,
            max_entries: MAX_PLAN_CACHE_ENTRIES,
            max_bytes: MAX_PLAN_CACHE_BYTES,
        },
    }
}

fn plan_cache_snapshot_at(root: &Path) -> PlanCacheSnapshot {
    let entries = scan_plan_cache_entries(&root.join("v1"));
    PlanCacheSnapshot {
        root: root.to_string_lossy().into_owned(),
        schema_version: PLAN_CACHE_SCHEMA_VERSION,
        schema_status: plan_cache_schema_status(root),
        entries: entries.len(),
        bytes: entries.iter().map(|entry| entry.1).sum(),
        max_entries: MAX_PLAN_CACHE_ENTRIES,
        max_bytes: MAX_PLAN_CACHE_BYTES,
    }
}

/// Plan-cache entries in eviction order (oldest first), bounded by the scan limit.
pub fn plan_cache_entries() -> Vec<PlanCacheEntryInfo> {
    let Some(entries_root) = plan_cache_entries_root() else {
        return Vec::new();
    };
    scan_plan_cache_entries(&entries_root)
        .into_iter()
        .map(|(path, bytes, modified_unix_seconds)| PlanCacheEntryInfo {
            plan_id: path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            bytes,
            modified_unix_seconds,
        })
        .collect()
}

/// Removes the persistent plan cache. Returns the number of entries removed.
pub fn clear_plan_cache() -> Result<usize, ApplicationError> {
    match plan_cache_root() {
        Some(root) => clear_plan_cache_at(&root),
        None => Err(ApplicationError::UnsafeOutput(
            "refusing to clear a cache directory that is not private to the current user"
                .to_string(),
        )),
    }
}

fn clear_plan_cache_at(root: &Path) -> Result<usize, ApplicationError> {
    let removed = scan_plan_cache_entries(&root.join("v1")).len();
    match fs::remove_dir_all(root) {
        Ok(()) => Ok(removed),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(ApplicationError::Io(error)),
    }
}

struct DtoExtractionCacheEntry {
    key: String,
    dtos: Vec<TypeScriptDto>,
    digest: String,
    serialized_size: usize,
}

static DTO_EXTRACTION_CACHE: OnceLock<Mutex<VecDeque<DtoExtractionCacheEntry>>> = OnceLock::new();

struct DtoGenerationCacheEntry {
    key: String,
    files: Vec<GeneratedFile>,
    digest: String,
    serialized_size: usize,
}

static DTO_GENERATION_CACHE: OnceLock<Mutex<VecDeque<DtoGenerationCacheEntry>>> = OnceLock::new();

fn content_digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[cfg(test)]
fn tamper_dto_extraction_entry(key: &str) -> bool {
    let Some(cache) = DTO_EXTRACTION_CACHE.get() else {
        return false;
    };
    let mut entries = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(entry) = entries.iter_mut().find(|entry| entry.key == key) else {
        return false;
    };
    let Some(dto) = entry.dtos.first_mut() else {
        return false;
    };
    dto.name.push_str("-tampered");
    true
}

fn extract_typescript_dtos_cached(
    source: &Path,
    source_fingerprint: &str,
) -> Result<(Vec<TypeScriptDto>, &'static str), ApplicationError> {
    let frontend_fingerprint =
        fingerprint_plugin_manifests(&[TypeScriptDtoFrontend::default().manifest])?;
    let cache_key = cache_key(
        "typescript-dto-extraction",
        &[
            ("source", source_fingerprint),
            ("frontend", &frontend_fingerprint),
        ],
    );
    let cache = DTO_EXTRACTION_CACHE.get_or_init(|| Mutex::new(VecDeque::new()));
    {
        let mut entries = cache.lock().map_err(|_| {
            ApplicationError::UnsafeOutput("DTO extraction cache lock was poisoned".to_string())
        })?;
        if let Some(position) = entries.iter().position(|entry| entry.key == cache_key) {
            let entry = entries.remove(position).ok_or_else(|| {
                ApplicationError::UnsafeOutput("DTO cache entry disappeared".to_string())
            })?;
            let serialized = serde_json::to_vec(&entry.dtos)
                .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
            if entry.digest == content_digest(&serialized) {
                let dtos = entry.dtos.clone();
                entries.push_back(entry);
                CacheCounters::record(&DTO_EXTRACTION_COUNTERS.hits);
                return Ok((dtos, "hit"));
            }
            CacheCounters::record(&DTO_EXTRACTION_COUNTERS.corrupted);
        }
    }

    let dtos = extract_typescript_dtos(source)?;
    let mut import_sources = BTreeSet::new();
    let imported_size = dtos
        .iter()
        .filter(|dto| {
            dto.source_span
                .as_ref()
                .is_some_and(|span| import_sources.insert(span.source_id.clone()))
        })
        .flat_map(|dto| dto.imports.iter())
        .map(|import| {
            std::mem::size_of::<universal_core::TypeScriptDtoImport>()
                + import.local_name.len()
                + import.imported_name.len()
                + import.module_specifier.len()
                + import.resolved_source_id.as_ref().map_or(0, String::len)
        })
        .sum::<usize>();
    let serialized = serde_json::to_vec(&dtos)
        .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
    let serialized_size = serialized
        .len()
        .saturating_add(
            dtos.iter()
                .flat_map(|dto| {
                    dto.source_span
                        .iter()
                        .chain(dto.properties.iter().flat_map(|property| {
                            property.source_span.iter().chain(property.type_span.iter())
                        }))
                })
                .map(|span| std::mem::size_of::<SourceSpan>() + span.source_id.len())
                .sum::<usize>(),
        )
        .saturating_add(imported_size);
    if serialized_size > MAX_DTO_CACHE_BYTES {
        CacheCounters::record(&DTO_EXTRACTION_COUNTERS.bypassed);
        return Ok((dtos, "bypass-oversized"));
    }
    let digest = content_digest(&serialized);

    let mut entries = cache.lock().map_err(|_| {
        ApplicationError::UnsafeOutput("DTO extraction cache lock was poisoned".to_string())
    })?;
    let mut total_size = entries
        .iter()
        .map(|entry| entry.serialized_size)
        .sum::<usize>();
    while entries.len() >= MAX_DTO_CACHE_ENTRIES
        || total_size.saturating_add(serialized_size) > MAX_DTO_CACHE_BYTES
    {
        let Some(evicted) = entries.pop_front() else {
            break;
        };
        total_size = total_size.saturating_sub(evicted.serialized_size);
        CacheCounters::record(&DTO_EXTRACTION_COUNTERS.evicted);
    }
    entries.push_back(DtoExtractionCacheEntry {
        key: cache_key,
        dtos: dtos.clone(),
        digest,
        serialized_size,
    });
    CacheCounters::record(&DTO_EXTRACTION_COUNTERS.misses);
    Ok((dtos, "miss"))
}

fn generate_dto_files_cached(
    target: DtoTarget,
    dtos: &[TypeScriptDto],
) -> Result<(Vec<GeneratedFile>, &'static str), ApplicationError> {
    let semantic_ir = semantic_ir_from_typescript_dtos(dtos)
        .map_err(|error| ApplicationError::Unsupported(error.to_string()))?;
    let manifest = match target {
        DtoTarget::Pydantic => PydanticDtoBackend::default().manifest,
        DtoTarget::Rust => RustDtoBackend::default().manifest,
    };
    let manifest_fingerprint = fingerprint_plugin_manifests(&[manifest])?;
    let dto_bytes = serde_json::to_vec(dtos)
        .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
    let dto_fingerprint = hex::encode(Sha256::digest(dto_bytes));
    let cache_key = cache_key(
        "typescript-dto-generation",
        &[
            ("dtos", &dto_fingerprint),
            ("target", target.target_id()),
            ("backend", &manifest_fingerprint),
        ],
    );
    let cache = DTO_GENERATION_CACHE.get_or_init(|| Mutex::new(VecDeque::new()));
    {
        let mut entries = cache.lock().map_err(|_| {
            ApplicationError::UnsafeOutput("DTO generation cache lock was poisoned".to_string())
        })?;
        if let Some(position) = entries.iter().position(|entry| entry.key == cache_key) {
            let entry = entries.remove(position).ok_or_else(|| {
                ApplicationError::UnsafeOutput("generated cache entry disappeared".to_string())
            })?;
            if entry.digest == generated_files_digest(&entry.files) {
                validate_generated_files(&entry.files)
                    .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
                let files = entry.files.clone();
                entries.push_back(entry);
                CacheCounters::record(&DTO_GENERATION_COUNTERS.hits);
                return Ok((files, "hit"));
            }
            CacheCounters::record(&DTO_GENERATION_COUNTERS.corrupted);
        }
    }

    let files = match target {
        DtoTarget::Pydantic => generate_with_backend(&PydanticDtoBackend::default(), &semantic_ir),
        DtoTarget::Rust => generate_with_backend(&RustDtoBackend::default(), &semantic_ir),
    }
    .map_err(|error| ApplicationError::Unsupported(error.to_string()))?;
    let serialized_size = files
        .iter()
        .map(|file| file.relative_path.len().saturating_add(file.contents.len()))
        .sum::<usize>();
    if serialized_size > MAX_GENERATED_CACHE_BYTES {
        CacheCounters::record(&DTO_GENERATION_COUNTERS.bypassed);
        return Ok((files, "bypass-oversized"));
    }
    let digest = generated_files_digest(&files);

    let mut entries = cache.lock().map_err(|_| {
        ApplicationError::UnsafeOutput("DTO generation cache lock was poisoned".to_string())
    })?;
    let mut total_size = entries
        .iter()
        .map(|entry| entry.serialized_size)
        .sum::<usize>();
    while entries.len() >= MAX_GENERATED_CACHE_ENTRIES
        || total_size.saturating_add(serialized_size) > MAX_GENERATED_CACHE_BYTES
    {
        let Some(evicted) = entries.pop_front() else {
            break;
        };
        total_size = total_size.saturating_sub(evicted.serialized_size);
        CacheCounters::record(&DTO_GENERATION_COUNTERS.evicted);
    }
    entries.push_back(DtoGenerationCacheEntry {
        key: cache_key,
        files: files.clone(),
        digest,
        serialized_size,
    });
    CacheCounters::record(&DTO_GENERATION_COUNTERS.misses);
    Ok((files, "miss"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DtoTarget {
    Pydantic,
    Rust,
}

struct DtoConversionRequest<'a> {
    project_name: &'a str,
    destination: &'a Path,
    targets: &'a [(String, DtoTarget)],
    expected_source_fingerprint: Option<&'a str>,
}

impl DtoTarget {
    pub fn from_spec(spec: &ArchitectureSpec) -> Option<Self> {
        if spec.mode != "convert" || spec.targets.len() != 1 {
            return None;
        }
        target_from_spec(spec.targets.get("backend")?)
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
            .map(|(role, target)| Some((role.clone(), target_from_spec(target)?)))
            .collect::<Option<Vec<_>>>()?;
        if targets.len() == 2
            && !(targets[0].0 == "backend"
                && targets[0].1 == Self::Pydantic
                && targets[1].0 == "shared"
                && targets[1].1 == Self::Rust)
        {
            return None;
        }
        Some(targets)
    }

    fn target_id(self) -> &'static str {
        match self {
            Self::Pydantic => "python-pydantic",
            Self::Rust => "rust-struct",
        }
    }

    fn operation_id(self) -> &'static str {
        match self {
            Self::Pydantic => "typescript-interface-to-pydantic",
            Self::Rust => "typescript-interface-to-rust-struct",
        }
    }

    fn plugin_id(self) -> &'static str {
        match self {
            Self::Pydantic => "universal-typescript-dto-pydantic",
            Self::Rust => "universal-typescript-dto-rust",
        }
    }
}

fn target_from_spec(target: &universal_core::TargetSpec) -> Option<DtoTarget> {
    if target.language.eq_ignore_ascii_case("python")
        && target
            .framework
            .as_deref()
            .is_some_and(|framework| framework.eq_ignore_ascii_case("pydantic"))
        && target
            .platform
            .as_deref()
            .is_none_or(|platform| platform.eq_ignore_ascii_case("server"))
    {
        return Some(DtoTarget::Pydantic);
    }
    if target.language.eq_ignore_ascii_case("rust")
        && target
            .framework
            .as_deref()
            .is_none_or(|framework| framework.eq_ignore_ascii_case("none"))
        && target
            .platform
            .as_deref()
            .is_none_or(|platform| platform.eq_ignore_ascii_case("library"))
    {
        return Some(DtoTarget::Rust);
    }
    None
}

fn plan_plugin_fingerprint(spec: &ArchitectureSpec) -> Result<String, ApplicationError> {
    let mut manifests = Vec::new();
    if spec.mode == "scaffold" {
        if spec.targets.contains_key("frontend") {
            manifests.push(ReactScaffoldBackend::default().manifest.clone());
        }
        if spec.targets.contains_key("backend") {
            manifests.push(FastApiScaffoldBackend::default().manifest.clone());
        }
    } else if spec.mode == "convert" {
        if is_module_spec(spec) {
            manifests.push(ApiPluginManifest {
                id: "universal-typescript-module-frontend".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                api_version: PLUGIN_API_VERSION,
                kind: PluginKind::LanguageFrontend,
                source: Some("typescript-modules".to_string()),
                target: None,
                language_or_framework_versions: vec![
                    "TypeScript exported declarations with scoped functions".to_string(),
                ],
                capabilities: vec!["extract-module-semantic-ir".to_string()],
                license: "MIT".to_string(),
                trust: PluginTrust::BuiltIn,
                dependencies: Vec::new(),
                toolchain_requirements: Vec::new(),
                conformance_suite: vec!["module-ir-round-trip".to_string()],
            });
        } else {
            manifests.push(TypeScriptDtoFrontend::default().manifest);
            let targets = DtoTarget::targets_from_spec(spec).ok_or_else(|| {
                ApplicationError::Unsupported(
                    "no conversion plugin backend is available for this specification".to_string(),
                )
            })?;
            for (_, target) in targets {
                manifests.push(match target {
                    DtoTarget::Pydantic => PydanticDtoBackend::default().manifest,
                    DtoTarget::Rust => RustDtoBackend::default().manifest,
                });
            }
        }
    }
    fingerprint_plugin_manifests(&manifests)
}

fn fingerprint_plugin_manifests(
    manifests: &[ApiPluginManifest],
) -> Result<String, ApplicationError> {
    let serialized = serde_json::to_vec(manifests)
        .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
    Ok(hex::encode(Sha256::digest(serialized)))
}

fn deterministic_plan_id(source: &str, spec: &str, plugins: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"universal-plan-cache-v4");
    hasher.update([0]);
    hasher.update(env!("CARGO_PKG_VERSION").as_bytes());
    hasher.update([0]);
    hasher.update(SEMANTIC_IR_SCHEMA_VERSION.to_be_bytes());
    hasher.update([0]);
    hasher.update(SEMANTIC_IR_VERSION.as_bytes());
    hasher.update([0]);
    hasher.update(PLUGIN_API_VERSION.to_be_bytes());
    hasher.update([0]);
    hasher.update(CACHE_KEY_SCHEMA_VERSION.to_be_bytes());
    hasher.update([0]);
    // Environment identity: path handling and tool availability differ by host.
    hasher.update(std::env::consts::OS.as_bytes());
    hasher.update([0]);
    hasher.update(std::env::consts::ARCH.as_bytes());
    hasher.update([0]);
    hasher.update(source.as_bytes());
    hasher.update([0]);
    hasher.update(spec.as_bytes());
    hasher.update([0]);
    hasher.update(plugins.as_bytes());
    hex::encode(hasher.finalize())
}

fn semantic_type_for_property(
    property: &universal_core::TypeScriptDtoProperty,
    source_id: &str,
    imports: &[universal_core::TypeScriptDtoImport],
    type_ids: &BTreeMap<String, String>,
    type_sources: &BTreeMap<String, String>,
) -> Result<TypeRef, String> {
    let span = property.type_span.clone().ok_or_else(|| {
        format!(
            "source type span is missing for property `{}`",
            property.name
        )
    })?;
    let parts = property
        .source_type
        .split('|')
        .map(str::trim)
        .collect::<Vec<_>>();
    let supported = parts
        .iter()
        .copied()
        .filter(|part| !matches!(*part, "null" | "undefined"))
        .collect::<Vec<_>>();
    if supported.len() != 1 {
        return Err(format!(
            "unsupported TypeScript type `{}`",
            property.source_type
        ));
    }

    let source_type = supported[0];
    let (base_type, is_array) = if let Some(element) = source_type.strip_suffix("[]") {
        (element.trim(), true)
    } else if source_type.starts_with("Array<") && source_type.ends_with('>') {
        (&source_type[6..source_type.len() - 1], true)
    } else {
        (source_type, false)
    };
    let kind = match base_type.trim() {
        "string" => TypeRefKind::Primitive(PrimitiveType::String),
        "number" => TypeRefKind::Primitive(PrimitiveType::Float),
        "boolean" => TypeRefKind::Primitive(PrimitiveType::Boolean),
        name => {
            let mut matching_imports = imports.iter().filter(|import| import.local_name == name);
            let type_id = if let Some(import) = matching_imports.next() {
                if matching_imports.next().is_some() {
                    return Err(format!(
                        "TypeScript type `{name}` has multiple imports and is ambiguous"
                    ));
                }
                let target_source = import.resolved_source_id.as_ref().ok_or_else(|| {
                    format!(
                        "TypeScript import `{}` for `{name}` is not a resolvable relative source file",
                        import.module_specifier
                    )
                })?;
                let imported_type_id = type_ids.get(&import.imported_name).ok_or_else(|| {
                    format!(
                        "imported TypeScript type `{}` is not an exported interface",
                        import.imported_name
                    )
                })?;
                if type_sources.get(&import.imported_name) != Some(target_source) {
                    return Err(format!(
                        "TypeScript import `{}` does not export interface `{}`",
                        import.module_specifier, import.imported_name
                    ));
                }
                imported_type_id
            } else {
                let type_id = type_ids
                    .get(name)
                    .ok_or_else(|| format!("unresolved TypeScript DTO type `{name}`"))?;
                if type_sources.get(name).map(String::as_str) != Some(source_id) {
                    return Err(format!(
                        "cross-file TypeScript type reference `{name}` requires a named relative import"
                    ));
                }
                type_id
            };
            TypeRefKind::Named(type_id.clone())
        }
    };
    let inner = TypeRef {
        span: span.clone(),
        kind,
    };
    let value = if is_array {
        TypeRef {
            span: span.clone(),
            kind: TypeRefKind::Array(Box::new(inner)),
        }
    } else {
        inner
    };
    let nullable = parts
        .iter()
        .any(|part| matches!(*part, "null" | "undefined"));
    Ok(if nullable {
        TypeRef {
            span,
            kind: TypeRefKind::Optional(Box::new(value)),
        }
    } else {
        value
    })
}

fn semantic_ir_from_typescript_dtos(dtos: &[TypeScriptDto]) -> Result<SemanticIr, PluginError> {
    if dtos.is_empty() {
        return Err(PluginError::Unsupported(
            "no DTO declarations were provided".to_string(),
        ));
    }

    let mut modules = BTreeMap::<String, SemanticModule>::new();
    let mut declaration_names = BTreeSet::new();
    let mut declaration_spans = BTreeMap::new();
    let mut type_ids = BTreeMap::new();
    let mut type_sources = BTreeMap::new();
    for dto in dtos {
        if let Some(unsupported) = &dto.unsupported {
            return Err(PluginError::Unsupported(unsupported.clone()));
        }
        if !declaration_names.insert(dto.name.as_str()) {
            return Err(PluginError::Unsupported(format!(
                "duplicate exported interface name `{}` cannot be emitted as one DTO set",
                dto.name
            )));
        }
        let declaration_span = dto.source_span.clone().ok_or_else(|| {
            PluginError::InvalidInput(format!(
                "source span is missing for interface `{}`",
                dto.name
            ))
        })?;
        let module_id = format!("module::{}", declaration_span.source_id);
        let declaration_id = format!("{module_id}::type::{}", dto.name);
        type_sources.insert(dto.name.clone(), declaration_span.source_id.clone());
        declaration_spans.insert(dto.name.clone(), declaration_span);
        type_ids.insert(dto.name.clone(), declaration_id);
    }

    for dto in dtos {
        let declaration_span = declaration_spans.get(&dto.name).cloned().ok_or_else(|| {
            PluginError::InvalidInput(format!(
                "source span is missing for interface `{}`",
                dto.name
            ))
        })?;
        let declaration_id = type_ids.get(&dto.name).cloned().ok_or_else(|| {
            PluginError::InvalidInput(format!(
                "semantic type ID is missing for interface `{}`",
                dto.name
            ))
        })?;
        let module_id = format!("module::{}", declaration_span.source_id);
        let mut property_names = BTreeSet::new();
        let mut fields = Vec::with_capacity(dto.properties.len());
        for (index, property) in dto.properties.iter().enumerate() {
            if let Some(unsupported) = &property.unsupported {
                return Err(PluginError::Unsupported(unsupported.clone()));
            }
            if !property_names.insert(property.name.as_str()) {
                return Err(PluginError::Unsupported(format!(
                    "duplicate property `{}` in interface `{}` cannot be emitted",
                    property.name, dto.name
                )));
            }
            let span = property.source_span.clone().ok_or_else(|| {
                PluginError::InvalidInput(format!(
                    "source span is missing for property `{}.{}`",
                    dto.name, property.name
                ))
            })?;
            let ty = semantic_type_for_property(
                property,
                &declaration_span.source_id,
                dto.imports.as_ref(),
                &type_ids,
                &type_sources,
            )
            .map_err(PluginError::Unsupported)?;
            fields.push(Field {
                id: format!("{declaration_id}::field::{index}::{}", property.name),
                name: property.name.clone(),
                span,
                ty,
                optional: property.optional,
            });
        }

        let module = modules
            .entry(declaration_span.source_id.clone())
            .or_insert_with(|| SemanticModule {
                id: module_id,
                name: declaration_span.source_id.clone(),
                span: declaration_span.clone(),
                declarations: Vec::new(),
            });
        module.span.start_byte = module.span.start_byte.min(declaration_span.start_byte);
        module.span.end_byte = module.span.end_byte.max(declaration_span.end_byte);
        module.declarations.push(Declaration {
            id: declaration_id,
            name: dto.name.clone(),
            span: declaration_span,
            kind: DeclarationKind::Type(TypeDeclaration {
                definition: TypeDefinition::Struct { fields },
            }),
        });
    }

    let mut modules = modules.into_values().collect::<Vec<_>>();
    for module in &mut modules {
        module
            .declarations
            .sort_by(|left, right| left.name.cmp(&right.name));
    }
    let ir = SemanticIr {
        metadata: SemanticIrMetadata {
            schema_version: universal_core::SEMANTIC_IR_SCHEMA_VERSION,
            ir_version: SEMANTIC_IR_VERSION.to_string(),
            source_language: "typescript".to_string(),
            required_features: vec![
                "modules".to_string(),
                "declarations".to_string(),
                "types".to_string(),
                "source-spans".to_string(),
            ],
        },
        modules,
    };
    let validation = ir.validate();
    if !validation.is_valid() {
        let messages = validation
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(PluginError::InvalidInput(format!(
            "TypeScript frontend produced invalid semantic IR: {messages}"
        )));
    }
    Ok(ir)
}

fn semantic_struct_declarations(ir: &SemanticIr) -> Result<Vec<&Declaration>, PluginError> {
    let validation = ir.validate();
    if !validation.is_valid() {
        return Err(PluginError::InvalidInput(
            "backend received structurally invalid semantic IR".to_string(),
        ));
    }
    let mut declarations = Vec::new();
    for module in &ir.modules {
        for declaration in &module.declarations {
            if !matches!(
                &declaration.kind,
                DeclarationKind::Type(TypeDeclaration {
                    definition: TypeDefinition::Struct { .. }
                })
            ) {
                return Err(PluginError::Unsupported(format!(
                    "backend cannot emit semantic declaration `{}`",
                    declaration.name
                )));
            }
            declarations.push(declaration);
        }
    }
    declarations.sort_by(|left, right| left.name.cmp(&right.name));
    if declarations.is_empty() {
        return Err(PluginError::Unsupported(
            "no DTO declarations were provided".to_string(),
        ));
    }
    Ok(declarations)
}

fn pydantic_type(
    ty: &TypeRef,
    optional_field: bool,
    type_names: &BTreeMap<String, String>,
) -> Option<String> {
    let (base, nullable) = match &ty.kind {
        TypeRefKind::Optional(inner) => (inner.as_ref(), true),
        _ => (ty, false),
    };
    let mapped = match &base.kind {
        TypeRefKind::Primitive(PrimitiveType::String) => "str".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Float) => "float".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Integer) => "int".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Boolean) => "bool".to_string(),
        TypeRefKind::Named(id) => type_names.get(id)?.clone(),
        TypeRefKind::Array(inner) => {
            let element = pydantic_type(inner, false, type_names)?;
            format!("list[{element}]")
        }
        _ => return None,
    };
    Some(if nullable || optional_field {
        format!("{mapped} | None")
    } else {
        mapped
    })
}

fn rust_type(
    ty: &TypeRef,
    optional_field: bool,
    type_names: &BTreeMap<String, String>,
) -> Option<String> {
    let (base, nullable) = match &ty.kind {
        TypeRefKind::Optional(inner) => (inner.as_ref(), true),
        _ => (ty, false),
    };
    let mapped = match &base.kind {
        TypeRefKind::Primitive(PrimitiveType::String) => "String".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Float) => "f64".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Integer) => "i64".to_string(),
        TypeRefKind::Primitive(PrimitiveType::Boolean) => "bool".to_string(),
        TypeRefKind::Named(id) => rust_identifier(type_names.get(id)?).ok()?,
        TypeRefKind::Array(inner) => {
            let element = rust_type(inner, false, type_names)?;
            format!("Vec<{element}>")
        }
        _ => return None,
    };
    Some(if nullable || optional_field {
        format!("Option<{mapped}>")
    } else {
        mapped
    })
}

fn collect_named_type_ids(ty: &TypeRef, ids: &mut BTreeSet<String>) {
    match &ty.kind {
        TypeRefKind::Named(id) => {
            ids.insert(id.clone());
        }
        TypeRefKind::Optional(inner) => {
            collect_named_type_ids(inner, ids);
        }
        TypeRefKind::Array(_) => {}
        TypeRefKind::Tuple(items) => {
            for item in items {
                collect_named_type_ids(item, ids);
            }
        }
        TypeRefKind::Union(variants) | TypeRefKind::Intersection(variants) => {
            for variant in variants {
                collect_named_type_ids(variant, ids);
            }
        }
        TypeRefKind::Generic { base, arguments } => {
            collect_named_type_ids(base, ids);
            for argument in arguments {
                collect_named_type_ids(argument, ids);
            }
        }
        TypeRefKind::Map { key, value } => {
            collect_named_type_ids(key, ids);
            collect_named_type_ids(value, ids);
        }
        TypeRefKind::Set(element) => collect_named_type_ids(element, ids),
        TypeRefKind::Function { parameters, result } => {
            for parameter in parameters {
                collect_named_type_ids(parameter, ids);
            }
            collect_named_type_ids(result, ids);
        }
        TypeRefKind::Primitive(_) => {}
    }
}

fn validate_rust_type_cycles(declarations: &[&Declaration]) -> Result<(), PluginError> {
    let mut graph = declarations
        .iter()
        .map(|declaration| (declaration.id.clone(), BTreeSet::new()))
        .collect::<BTreeMap<_, _>>();
    for declaration in declarations {
        let DeclarationKind::Type(TypeDeclaration {
            definition: TypeDefinition::Struct { fields },
        }) = &declaration.kind
        else {
            continue;
        };
        let mut references = BTreeSet::new();
        for field in fields {
            collect_named_type_ids(&field.ty, &mut references);
        }
        let edges = graph.get_mut(&declaration.id).ok_or_else(|| {
            PluginError::InvalidInput(format!(
                "semantic declaration ID `{}` is not unique",
                declaration.id
            ))
        })?;
        *edges = references;
    }

    let mut states = BTreeMap::<String, u8>::new();
    for root in graph.keys() {
        if states.get(root) == Some(&2) {
            continue;
        }
        let mut stack = vec![(root.clone(), false)];
        while let Some((id, exiting)) = stack.pop() {
            if exiting {
                states.insert(id, 2);
                continue;
            }
            match states.get(&id) {
                Some(1) => {
                    return Err(PluginError::Unsupported(
                        "by-value recursive DTO type cycles cannot be emitted as Rust structs without indirection"
                            .to_string(),
                    ));
                }
                Some(2) => continue,
                _ => {}
            }
            states.insert(id.clone(), 1);
            stack.push((id.clone(), true));
            if let Some(references) = graph.get(&id) {
                for reference in references.iter().rev() {
                    if states.get(reference) == Some(&1) {
                        return Err(PluginError::Unsupported(
                            "by-value recursive DTO type cycles cannot be emitted as Rust structs without indirection"
                                .to_string(),
                        ));
                    }
                    if states.get(reference) != Some(&2) {
                        stack.push((reference.clone(), false));
                    }
                }
            }
        }
    }
    Ok(())
}

struct PydanticDtoBackend {
    manifest: ApiPluginManifest,
}

impl Default for PydanticDtoBackend {
    fn default() -> Self {
        Self {
            manifest: ApiPluginManifest {
                id: "universal-typescript-dto-pydantic".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                api_version: PLUGIN_API_VERSION,
                kind: PluginKind::TargetBackend,
                source: Some("typescript-interfaces".to_string()),
                target: Some("python-pydantic".to_string()),
                language_or_framework_versions: vec![
                    "TypeScript DTO interfaces with local and relative named references"
                        .to_string(),
                ],
                capabilities: vec![
                    "pydantic-model-generation".to_string(),
                    "primitive-properties-and-arrays".to_string(),
                    "optional-and-nullable-properties".to_string(),
                    "same-file-named-interface-references".to_string(),
                    "relative-imported-interface-references".to_string(),
                ],
                license: "MIT".to_string(),
                trust: PluginTrust::BuiltIn,
                dependencies: Vec::new(),
                toolchain_requirements: Vec::new(),
                conformance_suite: vec![
                    "dto-golden-output".to_string(),
                    "unsupported-types-block".to_string(),
                ],
            },
        }
    }
}

impl Plugin for PydanticDtoBackend {
    fn manifest(&self) -> &ApiPluginManifest {
        &self.manifest
    }
}

impl TargetBackend<SemanticIr> for PydanticDtoBackend {
    fn generate(&self, ir: &SemanticIr) -> Result<Vec<GeneratedFile>, PluginError> {
        let declarations = semantic_struct_declarations(ir)?;
        let mut type_names = BTreeMap::new();
        let mut model_names = Vec::new();
        for declaration in &declarations {
            // TypeScript allows `class`/`from`/`None` as names; Python does not.
            let safe = python_dto_identifier(&declaration.name);
            if model_names.contains(&safe) {
                return Err(PluginError::Unsupported(format!(
                    "interface name `{}` collides with another interface after Python keyword renaming",
                    declaration.name
                )));
            }
            model_names.push(safe.clone());
            type_names.insert(declaration.id.clone(), safe);
        }
        let mut needs_field_import = false;
        let mut models = Vec::new();
        for declaration in declarations {
            let class_name = type_names
                .get(&declaration.id)
                .cloned()
                .expect("model name is registered");
            let fields = match &declaration.kind {
                DeclarationKind::Type(TypeDeclaration {
                    definition: TypeDefinition::Struct { fields },
                }) => fields,
                _ => {
                    return Err(PluginError::Unsupported(format!(
                        "backend cannot emit semantic declaration `{}`",
                        declaration.name
                    )));
                }
            };
            models.push(String::new());
            models.push(format!("class {class_name}(BaseModel):"));
            let mut field_names = BTreeSet::new();
            let mut class_lines = Vec::new();
            let mut class_needs_alias = false;
            for field in fields {
                if PYDANTIC_RESERVED_FIELDS.contains(&field.name.as_str()) {
                    return Err(PluginError::Unsupported(format!(
                        "property `{}` of interface `{}` shadows a Pydantic BaseModel attribute and cannot be emitted faithfully",
                        field.name, declaration.name
                    )));
                }
                let safe = python_dto_identifier(&field.name);
                if !field_names.insert(safe.clone()) {
                    return Err(PluginError::Unsupported(format!(
                        "properties of interface `{}` collide as `{safe}` after Python keyword renaming",
                        declaration.name
                    )));
                }
                let python_type = pydantic_type(&field.ty, field.optional, &type_names)
                    .ok_or_else(|| {
                        PluginError::Unsupported(format!(
                            "no Pydantic type mapping for {}.{}",
                            declaration.name, field.name
                        ))
                    })?;
                if safe == field.name {
                    let mut line = format!("    {safe}: {python_type}");
                    if field.optional {
                        line.push_str(" = None");
                    }
                    class_lines.push(line);
                } else {
                    // Keep the source spelling as the wire name instead of
                    // silently changing the model contract.
                    class_needs_alias = true;
                    let alias = format!("alias=\"{}\"", field.name);
                    if field.optional {
                        class_lines.push(format!(
                            "    {safe}: {python_type} = Field({alias}, default=None)"
                        ));
                    } else {
                        class_lines.push(format!("    {safe}: {python_type} = Field({alias})"));
                    }
                }
            }
            if class_needs_alias {
                needs_field_import = true;
                models.push("    model_config = ConfigDict(populate_by_name=True)".to_string());
            }
            if class_lines.is_empty() {
                models.push("    pass".to_string());
            } else {
                models.extend(class_lines);
            }
        }
        let mut model_lines = vec![
            "from __future__ import annotations".to_string(),
            if needs_field_import {
                "from pydantic import BaseModel, ConfigDict, Field".to_string()
            } else {
                "from pydantic import BaseModel".to_string()
            },
        ];
        model_lines.extend(models);
        for name in model_names {
            model_lines.push(String::new());
            model_lines.push(format!("{name}.model_rebuild()"));
        }
        let files = vec![GeneratedFile {
            relative_path: "backend/models.py".to_string(),
            contents: format!("{}\n", model_lines.join("\n")),
        }];
        validate_generated_files(&files)?;
        Ok(files)
    }
}

struct RustDtoBackend {
    manifest: ApiPluginManifest,
}

impl Default for RustDtoBackend {
    fn default() -> Self {
        Self {
            manifest: ApiPluginManifest {
                id: "universal-typescript-dto-rust".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                api_version: PLUGIN_API_VERSION,
                kind: PluginKind::TargetBackend,
                source: Some("typescript-interfaces".to_string()),
                target: Some("rust-struct".to_string()),
                language_or_framework_versions: vec![
                    "TypeScript DTO interfaces with local and relative named references"
                        .to_string(),
                ],
                capabilities: vec![
                    "rust-struct-generation".to_string(),
                    "primitive-properties-and-arrays".to_string(),
                    "optional-and-nullable-properties".to_string(),
                    "same-file-named-interface-references".to_string(),
                    "relative-imported-interface-references".to_string(),
                ],
                license: "MIT".to_string(),
                trust: PluginTrust::BuiltIn,
                dependencies: Vec::new(),
                toolchain_requirements: vec!["rustc".to_string()],
                conformance_suite: vec![
                    "dto-golden-output".to_string(),
                    "unsupported-types-block".to_string(),
                ],
            },
        }
    }
}

impl Plugin for RustDtoBackend {
    fn manifest(&self) -> &ApiPluginManifest {
        &self.manifest
    }
}

impl TargetBackend<SemanticIr> for RustDtoBackend {
    fn generate(&self, ir: &SemanticIr) -> Result<Vec<GeneratedFile>, PluginError> {
        let declarations = semantic_struct_declarations(ir)?;
        validate_rust_type_cycles(&declarations)?;
        let type_names = declarations
            .iter()
            .map(|declaration| (declaration.id.clone(), declaration.name.clone()))
            .collect::<BTreeMap<_, _>>();
        let mut lines = Vec::new();
        for declaration in declarations {
            let struct_name = rust_identifier(&declaration.name)?;
            lines.push("#[derive(Debug, Clone, PartialEq)]".to_string());
            lines.push(format!("pub struct {struct_name} {{"));
            let fields = match &declaration.kind {
                DeclarationKind::Type(TypeDeclaration {
                    definition: TypeDefinition::Struct { fields },
                }) => fields,
                _ => {
                    return Err(PluginError::Unsupported(format!(
                        "backend cannot emit semantic declaration `{}`",
                        declaration.name
                    )));
                }
            };
            for field in fields {
                let field_name = rust_identifier(&field.name)?;
                let field_type =
                    rust_type(&field.ty, field.optional, &type_names).ok_or_else(|| {
                        PluginError::Unsupported(format!(
                            "no Rust type mapping for {}.{}",
                            declaration.name, field.name
                        ))
                    })?;
                lines.push(format!("    pub {field_name}: {field_type},"));
            }
            lines.push("}".to_string());
            lines.push(String::new());
        }
        let files = vec![GeneratedFile {
            relative_path: "backend/models.rs".to_string(),
            contents: lines.join("\n"),
        }];
        validate_generated_files(&files)?;
        Ok(files)
    }
}

pub struct TypeScriptDtoFrontend {
    manifest: ApiPluginManifest,
}

struct ScaffoldRequest {
    project_name: String,
}

struct ReactScaffoldBackend {
    manifest: ApiPluginManifest,
}

impl Default for ReactScaffoldBackend {
    fn default() -> Self {
        Self {
            manifest: ApiPluginManifest {
                id: "universal-react-typescript-scaffold".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                api_version: PLUGIN_API_VERSION,
                kind: PluginKind::TargetBackend,
                source: None,
                target: Some("react-typescript".to_string()),
                language_or_framework_versions: vec![
                    "React 19".to_string(),
                    "TypeScript 5.7".to_string(),
                ],
                capabilities: vec!["deterministic-react-scaffold".to_string()],
                license: "MIT".to_string(),
                trust: PluginTrust::BuiltIn,
                dependencies: Vec::new(),
                toolchain_requirements: Vec::new(),
                conformance_suite: vec!["react-scaffold-golden-output".to_string()],
            },
        }
    }
}

impl Plugin for ReactScaffoldBackend {
    fn manifest(&self) -> &ApiPluginManifest {
        &self.manifest
    }
}

impl TargetBackend<ScaffoldRequest> for ReactScaffoldBackend {
    fn generate(&self, request: &ScaffoldRequest) -> Result<Vec<GeneratedFile>, PluginError> {
        let package_json = serde_json::to_string_pretty(&serde_json::json!({
            "name": format!("{}-frontend", project_slug(&request.project_name)),
            "private": true,
            "scripts": { "build": "tsc --noEmit" },
            "dependencies": { "react": "^19.0.0", "react-dom": "^19.0.0" },
            "devDependencies": {
                "typescript": "^5.7.0",
                "@types/react": "^19.0.0",
                "@types/react-dom": "^19.0.0"
            }
        }))
        .map_err(|error| PluginError::Failed(error.to_string()))?;
        Ok(vec![
            GeneratedFile {
                relative_path: "frontend/package.json".to_string(),
                contents: package_json,
            },
            GeneratedFile {
                relative_path: "frontend/tsconfig.json".to_string(),
                contents: "{\n  \"compilerOptions\": { \"target\": \"ES2022\", \"jsx\": \"react-jsx\", \"strict\": true, \"noEmit\": true },\n  \"include\": [\"src\"]\n}\n".to_string(),
            },
            GeneratedFile {
                relative_path: "frontend/src/main.tsx".to_string(),
                contents: "import React from 'react';\n\nexport function App() {\n  return <main><h1>Hello from UNIVERSAL</h1></main>;\n}\n\nexport default App;\n".to_string(),
            },
        ])
    }
}

struct FastApiScaffoldBackend {
    manifest: ApiPluginManifest,
}

impl Default for FastApiScaffoldBackend {
    fn default() -> Self {
        Self {
            manifest: ApiPluginManifest {
                id: "universal-python-fastapi-scaffold".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                api_version: PLUGIN_API_VERSION,
                kind: PluginKind::TargetBackend,
                source: None,
                target: Some("python-fastapi".to_string()),
                language_or_framework_versions: vec![
                    "Python 3.11+".to_string(),
                    "FastAPI 0.115+".to_string(),
                ],
                capabilities: vec!["deterministic-fastapi-scaffold".to_string()],
                license: "MIT".to_string(),
                trust: PluginTrust::BuiltIn,
                dependencies: Vec::new(),
                toolchain_requirements: Vec::new(),
                conformance_suite: vec!["fastapi-scaffold-golden-output".to_string()],
            },
        }
    }
}

impl Plugin for FastApiScaffoldBackend {
    fn manifest(&self) -> &ApiPluginManifest {
        &self.manifest
    }
}

impl TargetBackend<ScaffoldRequest> for FastApiScaffoldBackend {
    fn generate(&self, request: &ScaffoldRequest) -> Result<Vec<GeneratedFile>, PluginError> {
        let package_name = project_slug(&request.project_name);
        let app_title = serde_json::to_string(&request.project_name)
            .map_err(|error| PluginError::Failed(error.to_string()))?;
        Ok(vec![
            GeneratedFile {
                relative_path: "backend/pyproject.toml".to_string(),
                contents: format!(
                    "[project]\nname = \"{package_name}-api\"\nversion = \"0.1.0\"\nrequires-python = \">=3.11\"\ndependencies = [\"fastapi>=0.115\", \"uvicorn>=0.34\"]\n"
                ),
            },
            GeneratedFile {
                relative_path: "backend/main.py".to_string(),
                contents: format!(
                    "from fastapi import FastAPI\n\napp = FastAPI(title={app_title})\n\n@app.get(\"/health\")\ndef health() -> dict[str, str]:\n    return {{\"status\": \"ok\"}}\n"
                ),
            },
        ])
    }
}

impl Default for TypeScriptDtoFrontend {
    fn default() -> Self {
        Self {
            manifest: ApiPluginManifest {
                id: "universal-typescript-interface-frontend".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                api_version: PLUGIN_API_VERSION,
                kind: PluginKind::LanguageFrontend,
                source: Some("typescript-interfaces".to_string()),
                target: None,
                language_or_framework_versions: vec![
                    "TypeScript exported DTO interfaces with local and relative named references"
                        .to_string(),
                ],
                capabilities: vec![
                    "parse-exported-interfaces".to_string(),
                    "reject-syntax-errors".to_string(),
                    "resolve-same-file-named-types".to_string(),
                    "resolve-relative-imported-named-types".to_string(),
                ],
                license: "MIT".to_string(),
                trust: PluginTrust::BuiltIn,
                dependencies: Vec::new(),
                toolchain_requirements: Vec::new(),
                conformance_suite: vec![
                    "typescript-interface-snapshot".to_string(),
                    "invalid-path-rejected".to_string(),
                    "unsupported-types-block-before-ir-emission".to_string(),
                ],
            },
        }
    }
}

impl Plugin for TypeScriptDtoFrontend {
    fn manifest(&self) -> &ApiPluginManifest {
        &self.manifest
    }
}

impl LanguageFrontend for TypeScriptDtoFrontend {
    type Ir = SemanticIr;

    fn parse(&self, project: &ProjectSnapshot) -> Result<Self::Ir, PluginError> {
        validate_manifest(self.manifest())?;
        validate_project_snapshot(project)?;
        let mut sources = Vec::new();
        for file in &project.files {
            if Path::new(&file.path)
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| matches!(extension, "ts" | "tsx"))
            {
                sources.push((file.path.clone(), file.contents.as_bytes().to_vec()));
            }
        }
        if sources.is_empty() {
            return Err(PluginError::Unsupported(
                "project snapshot contains no TypeScript or TSX source files".to_string(),
            ));
        }
        let dtos = extract_typescript_dtos_from_sources(&sources)
            .map_err(|error| PluginError::Failed(error.to_string()))?;
        semantic_ir_from_typescript_dtos(&dtos)
    }
}

fn generate_with_backend<I: ?Sized>(
    backend: &impl TargetBackend<I>,
    ir: &I,
) -> Result<Vec<GeneratedFile>, PluginError> {
    validate_manifest(backend.manifest())?;
    let files = backend.generate(ir)?;
    validate_generated_files(&files)?;
    Ok(files)
}

fn rust_identifier(identifier: &str) -> Result<String, PluginError> {
    if matches!(identifier, "_" | "self" | "Self" | "super" | "crate") {
        return Err(PluginError::Unsupported(format!(
            "`{identifier}` cannot be emitted as a Rust identifier"
        )));
    }
    const KEYWORDS: &[&str] = &[
        "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "do",
        "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl", "in",
        "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref",
        "return", "static", "struct", "trait", "true", "try", "type", "typeof", "union", "unsafe",
        "unsized", "use", "virtual", "where", "while", "yield",
    ];
    if KEYWORDS.contains(&identifier) {
        Ok(format!("r#{identifier}"))
    } else {
        Ok(identifier.to_string())
    }
}

/// Python keywords that cannot appear as identifiers. TypeScript interfaces may
/// declare `class`, `from` or `None` as a name or property, so the DTO backend
/// renames them and keeps the source spelling as a Pydantic alias.
const PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

/// Pydantic BaseModel attributes a field must not shadow; renaming would change
/// the model contract, so these are refused instead.
const PYDANTIC_RESERVED_FIELDS: &[&str] = &[
    "model_config",
    "model_fields",
    "model_computed_fields",
    "model_extra",
    "model_fields_set",
    "model_dump",
    "model_dump_json",
    "model_validate",
    "model_validate_json",
    "model_copy",
    "model_json_schema",
    "model_rebuild",
];

fn python_dto_identifier(identifier: &str) -> String {
    if PYTHON_KEYWORDS.contains(&identifier) {
        format!("{identifier}_")
    } else {
        identifier.to_string()
    }
}

fn validate_unique_dto_members(dtos: &[TypeScriptDto]) -> Result<(), ApplicationError> {
    let mut declarations = BTreeSet::new();
    for dto in dtos {
        if !declarations.insert(dto.name.as_str()) {
            return Err(ApplicationError::Unsupported(format!(
                "duplicate exported interface name `{}` cannot be emitted as one DTO set",
                dto.name
            )));
        }
        let mut properties = BTreeSet::new();
        for property in &dto.properties {
            if !properties.insert(property.name.as_str()) {
                return Err(ApplicationError::Unsupported(format!(
                    "duplicate property `{}` in interface `{}` cannot be emitted",
                    property.name, dto.name
                )));
            }
        }
    }
    Ok(())
}

struct StagingDirectory {
    path: PathBuf,
    published: bool,
}

impl StagingDirectory {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            published: false,
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn mark_published(&mut self) {
        self.published = true;
    }
}

impl Drop for StagingDirectory {
    fn drop(&mut self) {
        if !self.published {
            if let Err(error) = fs::remove_dir_all(&self.path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    eprintln!(
                        "failed to clean staging directory {}: {error}",
                        self.path.display()
                    );
                }
            }
        }
    }
}

#[derive(Debug)]
pub enum ApplicationError {
    Project(universal_project::ProjectError),
    Spec(universal_config::SpecError),
    Io(std::io::Error),
    Unsupported(String),
    UnsafeOutput(String),
    Cancelled,
    SourceChanged,
}

impl std::fmt::Display for ApplicationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Project(error) => write!(formatter, "{error}"),
            Self::Spec(error) => write!(formatter, "{error}"),
            Self::Io(error) => write!(formatter, "I/O error: {error}"),
            Self::Unsupported(message) => write!(formatter, "unsupported operation: {message}"),
            Self::UnsafeOutput(message) => write!(formatter, "unsafe output path: {message}"),
            Self::Cancelled => formatter.write_str("operation cancelled before publish"),
            Self::SourceChanged => {
                formatter.write_str("source changed during conversion; retry with a stable source")
            }
        }
    }
}

impl std::error::Error for ApplicationError {}

impl From<universal_project::ProjectError> for ApplicationError {
    fn from(error: universal_project::ProjectError) -> Self {
        Self::Project(error)
    }
}

impl From<universal_config::SpecError> for ApplicationError {
    fn from(error: universal_config::SpecError) -> Self {
        Self::Spec(error)
    }
}

impl From<std::io::Error> for ApplicationError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

pub struct UniversalApplication;

impl UniversalApplication {
    pub fn list_plugins(&self) -> Vec<PluginManifest> {
        vec![
            PluginManifest {
                id: "universal-react-typescript-scaffold".to_string(),
                kind: "generator".to_string(),
                source: None,
                target: Some("react-typescript".to_string()),
                status: "implemented".to_string(),
                license: "project-license-MIT".to_string(),
                conformance_status: "scaffold-golden-tests".to_string(),
            },
            PluginManifest {
                id: "universal-python-fastapi-scaffold".to_string(),
                kind: "generator".to_string(),
                source: None,
                target: Some("python-fastapi".to_string()),
                status: "implemented".to_string(),
                license: "project-license-MIT".to_string(),
                conformance_status: "scaffold-golden-tests".to_string(),
            },
            PluginManifest {
                id: "universal-typescript-interface-frontend".to_string(),
                kind: "frontend".to_string(),
                source: Some("typescript-interfaces".to_string()),
                target: None,
                status: "partial-implemented".to_string(),
                license: "project-license-MIT".to_string(),
                conformance_status: "snapshot-path-and-syntax-tests".to_string(),
            },
            PluginManifest {
                id: "universal-typescript-dto-pydantic".to_string(),
                kind: "lowerer".to_string(),
                source: Some("typescript-interfaces".to_string()),
                target: Some("python-pydantic".to_string()),
                status: "partial-implemented".to_string(),
                license: "project-license-MIT".to_string(),
                conformance_status: "dto-golden-and-unsupported-block-tests".to_string(),
            },
            PluginManifest {
                id: "universal-typescript-dto-rust".to_string(),
                kind: "lowerer".to_string(),
                source: Some("typescript-interfaces".to_string()),
                target: Some("rust-struct".to_string()),
                status: "partial-implemented".to_string(),
                license: "project-license-MIT".to_string(),
                conformance_status: "dto-golden-and-rustc-compile-tests".to_string(),
            },
        ]
    }

    pub fn parse_typescript_syntax(
        &self,
        path: &Path,
    ) -> Result<Envelope<SyntaxParseReport>, ApplicationError> {
        let report = parse_typescript_syntax(path)?;
        Ok(Envelope::success("parsed-syntax-only", report))
    }

    pub fn convert_typescript_dtos(
        &self,
        source: &Path,
        project_name: &str,
        destination: &Path,
        target: DtoTarget,
    ) -> Result<Envelope<DtoConversionResult>, ApplicationError> {
        self.convert_typescript_dtos_for_targets(
            source,
            DtoConversionRequest {
                project_name,
                destination,
                targets: &[("backend".to_string(), target)],
                expected_source_fingerprint: None,
            },
            &|| false,
            &|| {},
        )
    }

    pub fn convert_typescript_dtos_for_spec(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
        destination: &Path,
    ) -> Result<Envelope<DtoConversionResult>, ApplicationError> {
        self.convert_typescript_dtos_for_spec_cancellable(
            source,
            spec,
            destination,
            || false,
            || {},
        )
    }

    pub fn convert_typescript_dtos_for_spec_cancellable(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
        destination: &Path,
        is_cancelled: impl Fn() -> bool,
        before_publish: impl Fn(),
    ) -> Result<Envelope<DtoConversionResult>, ApplicationError> {
        self.convert_typescript_dtos_for_spec_inner(
            source,
            spec,
            destination,
            None,
            &is_cancelled,
            &before_publish,
        )
    }

    pub fn convert_typescript_dtos_for_spec_cancellable_with_fingerprint(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
        destination: &Path,
        expected_source_fingerprint: &str,
        is_cancelled: impl Fn() -> bool,
        before_publish: impl Fn(),
    ) -> Result<Envelope<DtoConversionResult>, ApplicationError> {
        self.convert_typescript_dtos_for_spec_inner(
            source,
            spec,
            destination,
            Some(expected_source_fingerprint),
            &is_cancelled,
            &before_publish,
        )
    }

    fn convert_typescript_dtos_for_spec_inner<C, P>(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
        destination: &Path,
        expected_source_fingerprint: Option<&str>,
        is_cancelled: &C,
        before_publish: &P,
    ) -> Result<Envelope<DtoConversionResult>, ApplicationError>
    where
        C: Fn() -> bool,
        P: Fn(),
    {
        self.validate_conversion_spec(spec)?;
        let targets = DtoTarget::targets_from_spec(spec).ok_or_else(|| {
            ApplicationError::Unsupported(
                "no conversion plugin backend is available for this specification".to_string(),
            )
        })?;
        self.convert_typescript_dtos_for_targets(
            source,
            DtoConversionRequest {
                project_name: &spec.project_name,
                destination,
                targets: &targets,
                expected_source_fingerprint,
            },
            is_cancelled,
            before_publish,
        )
    }

    fn convert_typescript_dtos_for_targets<C, P>(
        &self,
        source: &Path,
        request: DtoConversionRequest<'_>,
        is_cancelled: &C,
        before_publish: &P,
    ) -> Result<Envelope<DtoConversionResult>, ApplicationError>
    where
        C: Fn() -> bool,
        P: Fn(),
    {
        let DtoConversionRequest {
            project_name,
            destination,
            targets,
            expected_source_fingerprint,
        } = request;
        if is_cancelled() {
            return Err(ApplicationError::Cancelled);
        }
        if targets.is_empty()
            || targets.len() > 2
            || targets.first().map(|(role, _)| role.as_str()) != Some("backend")
            || targets
                .iter()
                .any(|(role, _)| !matches!(role.as_str(), "backend" | "shared"))
            || targets.windows(2).any(|pair| pair[0].0 == pair[1].0)
        {
            return Err(ApplicationError::Unsupported(
                "conversion requires a backend target and optionally one shared target".to_string(),
            ));
        }
        if destination.exists() {
            return Err(ApplicationError::UnsafeOutput(format!(
                "{} already exists",
                destination.display()
            )));
        }
        let source_fingerprint = file_fingerprint(source)?;
        if expected_source_fingerprint
            .is_some_and(|expected| expected != source_fingerprint.as_str())
        {
            return Err(ApplicationError::SourceChanged);
        }
        let (dtos, parse_cache_status) =
            extract_typescript_dtos_cached(source, &source_fingerprint)?;
        if is_cancelled() {
            return Err(ApplicationError::Cancelled);
        }
        if dtos.is_empty() {
            return Err(ApplicationError::Unsupported(
                "no supported export interface declarations were found".to_string(),
            ));
        }
        validate_unique_dto_members(&dtos)?;
        let unsupported = dtos
            .iter()
            .flat_map(|dto| {
                dto.unsupported
                    .iter()
                    .chain(
                        dto.properties
                            .iter()
                            .filter_map(|property| property.unsupported.as_ref()),
                    )
                    .cloned()
            })
            .collect::<Vec<_>>();
        if !unsupported.is_empty() {
            return Err(ApplicationError::Unsupported(format!(
                "DTO conversion blocked: {}",
                unsupported.join("; ")
            )));
        }
        let parent = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .canonicalize()?;
        let name = destination.file_name().ok_or_else(|| {
            ApplicationError::UnsafeOutput("destination must name a new directory".to_string())
        })?;
        let destination = parent.join(name);
        let nonce = unique_operation_nonce();
        let staging = parent.join(format!(
            ".universal-dto-staging-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&staging)?;
        let mut staging_guard = StagingDirectory::new(staging);

        let mut files = Vec::new();
        let mut report_targets = Vec::new();
        let mut generation_cache_statuses = Vec::new();
        for (role, target) in targets {
            if is_cancelled() {
                return Err(ApplicationError::Cancelled);
            }
            let (generated_files, generation_cache_status) =
                generate_dto_files_cached(*target, &dtos)?;
            generation_cache_statuses.push(format!("{role}:{generation_cache_status}"));
            let target_root = staging_guard.path().join(role);
            fs::create_dir_all(&target_root)?;
            for file in generated_files {
                let relative_path = Path::new(&file.relative_path)
                    .strip_prefix("backend")
                    .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?
                    .to_path_buf();
                let relative_path = Path::new(role).join(relative_path);
                let generated_path = staging_guard.path().join(&relative_path);
                write_file(&generated_path, &file.contents)?;
                files.push(relative_path.to_string_lossy().replace('\\', "/"));
            }
            if *target == DtoTarget::Pydantic {
                let package_name = project_slug(project_name);
                write_file(
                    &target_root.join("pyproject.toml"),
                    &format!(
                        "[project]\nname = \"{package_name}-dto-api\"\nversion = \"0.1.0\"\nrequires-python = \">=3.11\"\ndependencies = [\"fastapi>=0.115\", \"pydantic>=2.10\", \"uvicorn>=0.34\"]\n"
                    ),
                )?;
                write_file(
                    &target_root.join("main.py"),
                    "from fastapi import FastAPI\n\napp = FastAPI(title=\"UNIVERSAL TypeScript DTO conversion\")\n\n@app.get(\"/health\")\ndef health() -> dict[str, str]:\n    return {\"status\": \"ok\"}\n",
                )?;
                files.extend(
                    [
                        Path::new(role).join("pyproject.toml"),
                        Path::new(role).join("main.py"),
                    ]
                    .into_iter()
                    .map(|path| path.to_string_lossy().replace('\\', "/")),
                );
            }
            report_targets.push(serde_json::json!({
                "role": role,
                "target": target.target_id(),
                "operation": target.operation_id(),
                "plugin": target.plugin_id()
            }));
        }
        let config_fingerprint = hex::encode(Sha256::digest(
            serde_json::to_vec(&serde_json::json!({
                "schema_version": SCHEMA_VERSION,
                "project_name": project_name,
                "source": "typescript-interfaces",
                "targets": &report_targets
            }))
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        ));
        let dto_names = dtos.iter().map(|dto| dto.name.clone()).collect::<Vec<_>>();
        let target_ids = targets
            .iter()
            .map(|(_, target)| target.target_id())
            .collect::<Vec<_>>();
        let operation_id = if targets.len() == 1 {
            targets[0].1.operation_id().to_string()
        } else {
            "typescript-interface-to-multi-target-dto".to_string()
        };
        let plugin_ids = targets
            .iter()
            .map(|(_, target)| target.plugin_id())
            .collect::<Vec<_>>();
        let report_target = if targets.len() == 1 {
            match targets[0].1 {
                DtoTarget::Pydantic => "Pydantic DTO models".to_string(),
                DtoTarget::Rust => "Rust structs".to_string(),
            }
        } else {
            targets
                .iter()
                .map(|(role, target)| format!("{role}: {}", target.target_id()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let generation_cache_status = generation_cache_statuses.join(",");
        files.extend(
            [
                "universal.manifest.json",
                "diagnostics.json",
                "provenance.json",
                "universal-report.md",
            ]
            .into_iter()
            .map(str::to_string),
        );
        let manifest = serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "status": "converted",
            "operation": &operation_id,
            "plugin": plugin_ids.join(","),
            "target": target_ids.join(","),
            "targets": &report_targets,
            "source_fingerprint": source_fingerprint,
            "config_fingerprint": config_fingerprint,
            "dto_names": dto_names,
            "parse_cache_status": parse_cache_status,
            "generation_cache_status": &generation_cache_status,
            "build_status": "not-run",
            "test_status": "not-run",
            "unsupported_features": ["TypeScript constructs outside primitive DTO properties"],
        });
        write_file(
            &staging_guard.path().join("universal.manifest.json"),
            &serde_json::to_string_pretty(&manifest)
                .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        )?;
        write_file(
            &staging_guard.path().join("diagnostics.json"),
            &serde_json::to_string_pretty(&serde_json::json!([{
                "code":"partial-dto-conversion",
                "severity":"warning",
                "stage":"lowering",
                "message":format!("Only the supported TypeScript DTO subset was converted to {report_target}."),
                "remediation":"Review unsupported constructs before integration."
            }]))
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        )?;
        write_file(
            &staging_guard.path().join("provenance.json"),
            &serde_json::to_string_pretty(&serde_json::json!({
                "schema_version": SCHEMA_VERSION,
                "operation":&operation_id,
                "plugin":plugin_ids.join(","),
                "targets":&report_targets,
                "source_fingerprint": source_fingerprint,
                "config_fingerprint": config_fingerprint,
                "dto_names": dto_names,
                "parse_cache_status": parse_cache_status,
                "generation_cache_status": &generation_cache_status,
                "unsupported_features":[
                    "functions and non-property interface members",
                    "inheritance and generic interfaces",
                    "readonly properties",
                    "nested arrays and unions with multiple non-null types",
                    "object/class types and arbitrary runtime behavior"
                ]
            }))
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        )?;
        write_file(
            &staging_guard.path().join("universal-report.md"),
            &format!(
                "# UNIVERSAL Conversion Report\n\n- Operation: TypeScript interface to {report_target}\n- Source fingerprint: {source_fingerprint}\n- DTO extraction cache: {parse_cache_status}\n- Generated output cache: {generation_cache_status}\n- Build status: not-run\n- Test status: not-run\n\n## Supported\n\n- string, number, boolean\n- primitive arrays\n- optional properties\n- unions containing one supported primitive plus null/undefined\n"
            ),
        )?;
        before_publish();
        if is_cancelled() {
            return Err(ApplicationError::Cancelled);
        }
        if file_fingerprint(source)? != source_fingerprint {
            return Err(ApplicationError::SourceChanged);
        }
        fs::rename(staging_guard.path(), &destination)?;
        staging_guard.mark_published();
        let output_fingerprint = file_fingerprint(&destination)?;
        let result = DtoConversionResult {
            schema_version: SCHEMA_VERSION,
            destination: destination.to_string_lossy().to_string(),
            source_fingerprint,
            config_fingerprint,
            output_fingerprint,
            target: target_ids.join(","),
            dtos,
            files,
            parse_cache_status: parse_cache_status.to_string(),
            generation_cache_status,
            cache_environment: cache_environment(),
            build_status: "not-run".to_string(),
            test_status: "not-run".to_string(),
        };
        Ok(Envelope {
            ok: true,
            status: "converted".to_string(),
            request_id: None,
            data: result,
            diagnostics: vec![Diagnostic {
                code: "partial-dto-conversion".to_string(),
                severity: Severity::Warning,
                stage: "lowering".to_string(),
                message: format!(
                    "Only supported TypeScript interface declarations were converted to {report_target}."
                ),
                remediation: Some(
                    "Review unsupported or approximated constructs before using generated models."
                        .to_string(),
                ),
            }],
            next_actions: vec![
                "run explicit local validation before integration".to_string(),
            ],
        })
    }

    pub fn analyze(&self, path: &Path) -> Result<Envelope<ProjectAnalysis>, ApplicationError> {
        let analysis = analyze_project(path)?;
        Ok(Envelope::success("analyzed", analysis))
    }

    pub fn validate_spec(
        &self,
        text: &str,
    ) -> Result<Envelope<ArchitectureSpec>, ApplicationError> {
        let spec = validate_and_parse(text)?;
        Ok(Envelope::success("valid", spec))
    }

    pub fn validate_scaffold_spec(&self, spec: &ArchitectureSpec) -> Result<(), ApplicationError> {
        if spec.mode != "scaffold" {
            return Err(ApplicationError::Unsupported(
                "existing-project convert and re-architect modes are not implemented".to_string(),
            ));
        }
        if spec.targets.is_empty()
            || spec
                .targets
                .keys()
                .any(|role| !matches!(role.as_str(), "frontend" | "backend"))
        {
            return Err(ApplicationError::Unsupported(
                "scaffolding currently supports only frontend and backend target roles".to_string(),
            ));
        }
        let has_frontend = spec.targets.get("frontend").is_some_and(|target| {
            target.language.eq_ignore_ascii_case("typescript")
                && target
                    .framework
                    .as_deref()
                    .is_some_and(|framework| framework.eq_ignore_ascii_case("react"))
                && target
                    .platform
                    .as_deref()
                    .is_none_or(|platform| platform.eq_ignore_ascii_case("web"))
        });
        let has_backend = spec.targets.get("backend").is_some_and(|target| {
            target.language.eq_ignore_ascii_case("python")
                && target
                    .framework
                    .as_deref()
                    .is_some_and(|framework| framework.eq_ignore_ascii_case("fastapi"))
                && target
                    .platform
                    .as_deref()
                    .is_none_or(|platform| platform.eq_ignore_ascii_case("server"))
        });
        if (spec.targets.contains_key("frontend") && !has_frontend)
            || (spec.targets.contains_key("backend") && !has_backend)
            || (!has_frontend && !has_backend)
        {
            return Err(ApplicationError::Unsupported(
                "the requested target combination is not implemented as a scaffold".to_string(),
            ));
        }
        Ok(())
    }

    pub fn validate_conversion_spec(
        &self,
        spec: &ArchitectureSpec,
    ) -> Result<(), ApplicationError> {
        if DtoTarget::targets_from_spec(spec).is_none() && !is_module_spec(spec) {
            return Err(ApplicationError::Unsupported(
                "supported conversion specs use a backend target and optionally one shared target, each using python + pydantic + server, rust + library, python + dataclasses + server, or rust + module + library"
                    .to_string(),
            ));
        }
        Ok(())
    }

    pub fn validate_supported_spec(&self, spec: &ArchitectureSpec) -> Result<(), ApplicationError> {
        if spec.mode == "scaffold" {
            self.validate_scaffold_spec(spec)
        } else {
            self.validate_conversion_spec(spec)
        }
    }

    pub fn create_plan(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
    ) -> Result<Envelope<CompilerPlan>, ApplicationError> {
        self.create_plan_inner(source, spec, None)
    }

    /// Create a conversion plan with an installed dependency-resolver plugin.
    ///
    /// Accepted mappings and resolver diagnostics are part of the plan, and the
    /// resolver identity participates in the deterministic plan ID.
    pub fn create_plan_with_dependency_resolver(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
        resolver: &dyn ExternalDependencyResolver,
    ) -> Result<Envelope<CompilerPlan>, ApplicationError> {
        self.create_plan_inner(source, spec, Some(resolver))
    }

    fn create_plan_inner(
        &self,
        source: &Path,
        spec: &ArchitectureSpec,
        dependency_resolver: Option<&dyn ExternalDependencyResolver>,
    ) -> Result<Envelope<CompilerPlan>, ApplicationError> {
        self.validate_supported_spec(spec)?;
        let source_fingerprint = file_fingerprint(source)?;
        let spec_json = serde_json::to_vec(spec)
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
        let spec_fingerprint = hex::encode(Sha256::digest(&spec_json));
        let module_conversion = spec.mode == "convert" && is_module_spec(spec);

        let mut nodes = Vec::new();
        let mut unsupported_features = Vec::new();
        for (role, target) in &spec.targets {
            let kind = match role.as_str() {
                "frontend" => "frontend-scaffold",
                "backend" if spec.mode == "convert" && module_conversion => {
                    "typescript-module-lowering"
                }
                "shared" if spec.mode == "convert" && module_conversion => {
                    "typescript-module-lowering"
                }
                "backend" if spec.mode == "convert" => "typescript-dto-lowering",
                "shared" if spec.mode == "convert" => "typescript-dto-lowering",
                "backend" => "backend-scaffold",
                _ => "unsupported-target",
            };
            nodes.push(IrNode {
                kind: kind.to_string(),
                name: format!("{role}-{}", spec.project_name),
                language: Some(target.language.clone()),
                framework: target.framework.clone(),
                platform: target.platform.clone(),
                status: if spec.mode == "convert" {
                    "partial".to_string()
                } else {
                    "scaffold-supported".to_string()
                },
            });
        }
        if spec.mode == "convert" {
            unsupported_features.push(if module_conversion {
                "TypeScript features outside the semantic module frontend subset are unsupported"
                    .to_string()
            } else {
                "TypeScript features outside exported primitive DTO interfaces are unsupported"
                    .to_string()
            });
        } else {
            unsupported_features
                .push("existing-source semantic conversion is not implemented".to_string());
            unsupported_features.push(
                "source AST, symbol graph, semantics, and lowering are not implemented".to_string(),
            );
        }

        let (semantic_ir, semantic_ir_gap) = if spec.mode == "convert" {
            if module_conversion {
                match universal_project::read_module_sources(source) {
                    Ok((language, sources)) => {
                        let extracted = match language {
                            universal_project::SourceLanguage::Python => {
                                universal_project::extract_python_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::Go => {
                                universal_project::extract_go_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::TypeScript => {
                                extract_typescript_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::Java => {
                                universal_project::extract_java_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::Rust => {
                                universal_project::extract_rust_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::C => {
                                universal_project::extract_c_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::Cpp => {
                                universal_project::extract_cpp_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::CSharp => {
                                universal_project::extract_csharp_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::Kotlin => {
                                universal_project::extract_kotlin_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::Dart => {
                                universal_project::extract_dart_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::Swift => {
                                universal_project::extract_swift_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::Scala => {
                                universal_project::extract_scala_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::Zig => {
                                universal_project::extract_zig_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::Php => {
                                universal_project::extract_php_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::VBNet => {
                                universal_project::extract_vbnet_semantic_ir(&sources)
                            }
                            universal_project::SourceLanguage::ObjectiveC => {
                                universal_project::extract_objc_semantic_ir(&sources)
                            }
                        };
                        match extracted {
                            Ok(ir) => (Some(ir), None),
                            Err(error) => (None, Some(error.to_string())),
                        }
                    }
                    Err(error) => (None, Some(error.to_string())),
                }
            } else {
                match extract_typescript_dtos(source) {
                    Ok(dtos) => match semantic_ir_from_typescript_dtos(&dtos) {
                        Ok(ir) => (Some(ir), None),
                        Err(error) => (None, Some(error.to_string())),
                    },
                    Err(error) => (None, Some(error.to_string())),
                }
            }
        } else {
            (None, None)
        };
        if let Some(gap) = &semantic_ir_gap {
            unsupported_features.push(format!("semantic IR unavailable: {gap}"));
        }
        let target_ir_gap = if spec.mode == "convert"
            && spec
                .targets
                .values()
                .any(|target| target.language.eq_ignore_ascii_case("rust"))
        {
            semantic_ir.as_ref().and_then(|ir| {
                semantic_struct_declarations(ir)
                    .and_then(|declarations| validate_rust_type_cycles(&declarations))
                    .err()
                    .map(|error| error.to_string())
            })
        } else {
            None
        };
        if let Some(gap) = &target_ir_gap {
            unsupported_features.push(format!("target compatibility gap: {gap}"));
        }

        let mut diagnostics = vec![Diagnostic {
            code: if spec.mode == "convert" {
                "partial-conversion".to_string()
            } else {
                "scaffold-only".to_string()
            },
            severity: Severity::Warning,
            stage: "planning".to_string(),
            message: if spec.mode == "convert" {
                if module_conversion {
                    "Only the supported TypeScript module subset is converted.".to_string()
                } else {
                    "Only exported primitive TypeScript DTO interfaces are supported.".to_string()
                }
            } else {
                "Existing source logic is not translated by scaffold mode.".to_string()
            },
            remediation: Some(if spec.mode == "convert" {
                if module_conversion {
                    "Review the semantic frontend support boundary and any reported gaps."
                        .to_string()
                } else {
                    "Review the supported TypeScript DTO subset and any reported gaps.".to_string()
                }
            } else {
                "Use a documented semantic conversion plugin before migration mode.".to_string()
            }),
        }];
        if let Some(gap) = semantic_ir_gap {
            diagnostics.push(Diagnostic {
                code: "semantic-ir-unavailable".to_string(),
                severity: Severity::Warning,
                stage: "frontend-analysis".to_string(),
                message: gap,
                remediation: Some(
                    "Resolve the reported syntax or unsupported DTO feature before conversion."
                        .to_string(),
                ),
            });
        }
        if let Some(gap) = target_ir_gap {
            diagnostics.push(Diagnostic {
                code: "target-compatibility-gap".to_string(),
                severity: Severity::Warning,
                stage: "target-lowering".to_string(),
                message: gap,
                remediation: Some(
                    "Add collection indirection to recursive fields or use a backend with explicit recursive-type lowering."
                        .to_string(),
                ),
            });
        }
        let mut dependency_mappings = Vec::new();
        let mut resolver_fingerprint = String::new();
        if let Some(resolver) = dependency_resolver {
            let analysis = self.analyze(source)?.data;
            let ecosystems = target_ecosystems(spec);
            if !ecosystems.is_empty() {
                let resolution = resolve_project_dependencies(resolver, &analysis, &ecosystems)?;
                dependency_mappings = resolution.mappings;
                diagnostics.extend(resolution.diagnostics);
            }
            resolver_fingerprint = format!("{}@{}", resolver.id(), resolver.version());
        }
        let plugin_fingerprint = plan_plugin_fingerprint(spec)?;
        let plugin_fingerprint = format!("{plugin_fingerprint}:{resolver_fingerprint}");
        let plan_id =
            deterministic_plan_id(&source_fingerprint, &spec_fingerprint, &plugin_fingerprint);
        let plan = CompilerPlan {
            schema_version: SCHEMA_VERSION,
            plan_id,
            source_fingerprint,
            spec_fingerprint,
            status: "planned".to_string(),
            mode: spec.mode.clone(),
            ir: LayeredIr {
                schema_version: SCHEMA_VERSION,
                source: if semantic_ir.is_some() {
                    "validated-typescript-dto-semantic-ir; no general source semantic IR"
                        .to_string()
                } else if spec.mode == "convert" {
                    "typescript-dto-syntax-only; no general source semantic IR".to_string()
                } else {
                    "scaffold-only; no source semantic IR".to_string()
                },
                nodes,
                unsupported_features,
            },
            semantic_ir,
            operations: vec![PlanOperation {
                kind: "create".to_string(),
                scope: "new-output-directory".to_string(),
                approval: "not-required-for-plan".to_string(),
            }],
            compatibility: if spec.mode == "convert" {
                "partial".to_string()
            } else {
                "scaffold-supported".to_string()
            },
            diagnostics,
            cache_status: "miss".to_string(),
            dependency_mappings,
        };
        let persistent_root = plan_cache_root();
        let mut plan = plan;
        let expected_cache_value = serde_json::to_value(&plan)
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
        let Some(persistent_root) = persistent_root else {
            // The shared cache path is a link, is not private to this user, or
            // is not writable: bypass every persistent cache level instead of
            // trusting pre-created state.
            plan.cache_status = "unavailable".to_string();
            plan.diagnostics.push(Diagnostic {
                code: "cache-untrusted".to_string(),
                severity: Severity::Warning,
                stage: "planning".to_string(),
                message: "The persistent cache directory is not private to the current user; the cache was bypassed.".to_string(),
                remediation: Some(
                    "Remove the shared cache directory or restrict it to the current user."
                        .to_string(),
                ),
            });
            CacheCounters::record(&PLAN_CACHE_COUNTERS.bypassed);
            return Ok(Envelope::success("planned", plan));
        };
        let schema_status = migrate_plan_cache_schema(&persistent_root);
        let cache_root = persistent_root.join("v1").join(&plan.plan_id);
        let cache_file = cache_root.join("plan.json");
        let (cached, invalid_cache) = if schema_status == "future" {
            plan.cache_status = "unavailable".to_string();
            plan.diagnostics.push(Diagnostic {
                code: "cache-schema-newer".to_string(),
                severity: Severity::Warning,
                stage: "planning".to_string(),
                message: format!(
                    "Plan cache schema is newer than this build ({schema_status}); the cache was bypassed."
                ),
                remediation: Some("Upgrade UNIVERSAL or clear the plan cache.".to_string()),
            });
            CacheCounters::record(&PLAN_CACHE_COUNTERS.bypassed);
            (false, false)
        } else {
            match fs::read(&cache_file) {
                Ok(bytes) => {
                    let cached = serde_json::from_slice::<serde_json::Value>(&bytes).ok();
                    let valid = cached.as_ref() == Some(&expected_cache_value);
                    (valid, !valid)
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (false, false),
                Err(error) => {
                    plan.cache_status = "unavailable".to_string();
                    plan.diagnostics.push(Diagnostic {
                        code: "cache-read-failed".to_string(),
                        severity: Severity::Warning,
                        stage: "planning".to_string(),
                        message: format!("Plan cache could not be read: {error}"),
                        remediation: Some("Check temporary-directory permissions.".to_string()),
                    });
                    (false, false)
                }
            }
        };
        if cached {
            plan.cache_status = "hit".to_string();
            CacheCounters::record(&PLAN_CACHE_COUNTERS.hits);
        } else if plan.cache_status != "unavailable" {
            if invalid_cache {
                plan.diagnostics.push(Diagnostic {
                    code: "cache-invalidated".to_string(),
                    severity: Severity::Warning,
                    stage: "planning".to_string(),
                    message:
                        "Cached plan did not match the current deterministic plan and was replaced."
                            .to_string(),
                    remediation: None,
                });
            }
            match write_plan_cache_entry(&cache_root, &expected_cache_value) {
                Ok(()) => {
                    plan.cache_status = "miss".to_string();
                    CacheCounters::record(&PLAN_CACHE_COUNTERS.misses);
                    let evicted = enforce_plan_cache_bounds(
                        &persistent_root.join("v1"),
                        MAX_PLAN_CACHE_ENTRIES,
                        MAX_PLAN_CACHE_BYTES,
                    );
                    for _ in 0..evicted {
                        CacheCounters::record(&PLAN_CACHE_COUNTERS.evicted);
                    }
                }
                Err(error) => {
                    plan.cache_status = "unavailable".to_string();
                    plan.diagnostics.push(Diagnostic {
                        code: "cache-write-failed".to_string(),
                        severity: Severity::Warning,
                        stage: "planning".to_string(),
                        message: format!("Plan cache could not be written: {error}"),
                        remediation: Some("Check temporary-directory permissions.".to_string()),
                    });
                }
            }
        }
        Ok(Envelope::success("planned", plan))
    }

    pub fn scaffold(
        &self,
        spec: &ArchitectureSpec,
        destination: &Path,
    ) -> Result<Envelope<ScaffoldResult>, ApplicationError> {
        self.validate_scaffold_spec(spec)?;

        if destination.exists() {
            return Err(ApplicationError::UnsafeOutput(format!(
                "{} already exists",
                destination.display()
            )));
        }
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

        let has_frontend = spec.targets.get("frontend").is_some_and(|t| {
            t.language.eq_ignore_ascii_case("typescript")
                && t.framework
                    .as_deref()
                    .is_some_and(|f| f.eq_ignore_ascii_case("react"))
                && t.platform
                    .as_deref()
                    .is_none_or(|p| p.eq_ignore_ascii_case("web"))
        });
        let has_backend = spec.targets.get("backend").is_some_and(|t| {
            t.language.eq_ignore_ascii_case("python")
                && t.framework
                    .as_deref()
                    .is_some_and(|f| f.eq_ignore_ascii_case("fastapi"))
                && t.platform
                    .as_deref()
                    .is_none_or(|p| p.eq_ignore_ascii_case("server"))
        });
        let nonce = unique_operation_nonce();
        let staging = parent.join(format!(".universal-staging-{}-{nonce}", std::process::id()));
        fs::create_dir(&staging)?;
        let result =
            self.generate_scaffold(spec, &staging, &destination, has_frontend, has_backend);
        let mut envelope = match result {
            Ok(envelope) => envelope,
            Err(error) => {
                if let Err(cleanup_error) = fs::remove_dir_all(&staging) {
                    return Err(ApplicationError::UnsafeOutput(format!(
                        "{error}; failed to clean staging directory: {cleanup_error}"
                    )));
                }
                return Err(error);
            }
        };
        if let Err(error) = fs::rename(&staging, &destination) {
            if let Err(cleanup_error) = fs::remove_dir_all(&staging) {
                return Err(ApplicationError::UnsafeOutput(format!(
                    "failed to publish scaffold: {error}; failed to clean staging directory: {cleanup_error}"
                )));
            }
            return Err(ApplicationError::Io(error));
        }
        envelope.data.destination = destination.to_string_lossy().to_string();
        envelope.data.output_fingerprint = file_fingerprint(&destination)?;
        Ok(envelope)
    }

    pub fn replace_scaffold(
        &self,
        spec: &ArchitectureSpec,
        destination: &Path,
        confirmation: &str,
    ) -> Result<Envelope<ScaffoldResult>, ApplicationError> {
        self.validate_scaffold_spec(spec)?;
        if confirmation != "UNIVERSAL-REPLACE-CONFIRMED" {
            return Err(ApplicationError::UnsafeOutput(
                "destructive replacement requires the exact typed confirmation UNIVERSAL-REPLACE-CONFIRMED"
                    .to_string(),
            ));
        }
        if !destination.is_dir() {
            return Err(ApplicationError::UnsafeOutput(format!(
                "{} does not exist or is not a directory",
                destination.display()
            )));
        }
        let destination = destination.canonicalize()?;
        let parent = destination.parent().ok_or_else(|| {
            ApplicationError::UnsafeOutput("destination has no parent".to_string())
        })?;
        let nonce = unique_operation_nonce();
        let candidate = parent.join(format!(
            ".universal-replacement-{}-{nonce}",
            std::process::id()
        ));
        let backup = parent.join(format!(".universal-backup-{}-{nonce}", std::process::id()));

        let generated = self.scaffold(spec, &candidate)?;
        let journal = TransactionJournal::begin(
            parent,
            "replace-scaffold",
            &destination,
            Some(&candidate),
            Some(&backup),
        )?;
        if let Err(error) = fs::rename(&destination, &backup) {
            let _ = fs::remove_dir_all(&candidate);
            journal.commit()?;
            return Err(ApplicationError::Io(error));
        }
        journal.advance("destination-moved")?;
        if let Err(error) = fs::rename(&candidate, &destination) {
            if let Err(restore_error) = fs::rename(&backup, &destination) {
                // The journal remains so `recover` can retry the rollback.
                return Err(ApplicationError::UnsafeOutput(format!(
                    "replacement failed: {error}; backup restore failed: {restore_error}"
                )));
            }
            journal.commit()?;
            return Err(ApplicationError::Io(error));
        }
        journal.advance("published")?;
        journal.commit()?;

        let mut envelope = generated;
        envelope.data.destination = destination.to_string_lossy().to_string();
        envelope.data.output_fingerprint = file_fingerprint(&destination)?;
        envelope.diagnostics.push(Diagnostic {
            code: "backup-created".to_string(),
            severity: Severity::Info,
            stage: "replacement".to_string(),
            message: format!(
                "A complete sibling backup is retained at {}.",
                backup.display()
            ),
            remediation: Some(
                "Use the restore command to recover this backup until you remove it manually."
                    .to_string(),
            ),
        });
        Ok(envelope)
    }

    pub fn list_backups(&self, parent: &Path) -> Result<Vec<PathBuf>, ApplicationError> {
        let root = parent.canonicalize()?;
        let mut backups = Vec::new();
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            let name = entry.file_name();
            if name.to_string_lossy().starts_with(".universal-backup-") && entry.path().is_dir() {
                backups.push(entry.path());
            }
        }
        backups.sort();
        Ok(backups)
    }

    pub fn list_history(&self, root: &Path) -> Result<Vec<HistoryEntry>, ApplicationError> {
        let root = root.canonicalize()?;
        let mut pending = vec![(root.clone(), 0usize)];
        let mut scanned_entries = 0usize;
        let mut scanned_manifest_bytes = 0u64;
        let mut history = Vec::new();
        while let Some((directory, depth)) = pending.pop() {
            for entry in fs::read_dir(&directory)? {
                scanned_entries += 1;
                if scanned_entries > MAX_HISTORY_SCAN_ENTRIES {
                    return Err(universal_project::ProjectError::Scan(format!(
                        "history scan exceeds the {MAX_HISTORY_SCAN_ENTRIES}-entry limit"
                    ))
                    .into());
                }
                let entry = entry?;
                let file_type = entry.file_type()?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if file_type.is_dir() {
                    if is_ignored_history_directory(&name) {
                        continue;
                    }
                    if depth >= MAX_HISTORY_DEPTH {
                        return Err(universal_project::ProjectError::Scan(format!(
                            "history scan exceeds the maximum directory depth of {MAX_HISTORY_DEPTH}"
                        ))
                        .into());
                    }
                    pending.push((entry.path(), depth + 1));
                    continue;
                }
                if !file_type.is_file() || name != "universal.manifest.json" {
                    continue;
                }
                let manifest_path = entry.path();
                let metadata = entry.metadata()?;
                if metadata.len() > MAX_HISTORY_MANIFEST_BYTES {
                    return Err(universal_project::ProjectError::Scan(format!(
                        "history manifest exceeds the {MAX_HISTORY_MANIFEST_BYTES}-byte limit: {}",
                        manifest_path.display()
                    ))
                    .into());
                }
                if history.len() >= MAX_HISTORY_MANIFESTS {
                    return Err(universal_project::ProjectError::Scan(format!(
                        "history scan exceeds the {MAX_HISTORY_MANIFESTS}-manifest limit"
                    ))
                    .into());
                }
                scanned_manifest_bytes = scanned_manifest_bytes
                    .checked_add(metadata.len())
                    .ok_or_else(|| {
                        universal_project::ProjectError::Scan(
                            "history manifest size total overflowed".to_string(),
                        )
                    })?;
                if scanned_manifest_bytes > MAX_HISTORY_TOTAL_MANIFEST_BYTES {
                    return Err(universal_project::ProjectError::Scan(format!(
                        "history scan exceeds the {MAX_HISTORY_TOTAL_MANIFEST_BYTES}-byte manifest limit"
                    ))
                    .into());
                }
                let manifest_bytes = fs::read(&manifest_path)?;
                let manifest = serde_json::from_slice::<serde_json::Value>(&manifest_bytes)
                    .map_err(|error| {
                        universal_project::ProjectError::Scan(format!(
                            "invalid history manifest {}: {error}",
                            manifest_path.display()
                        ))
                    })?;
                let schema_version = manifest
                    .get("schema_version")
                    .and_then(serde_json::Value::as_u64);
                let status = manifest.get("status").and_then(serde_json::Value::as_str);
                let operation = manifest
                    .get("operation")
                    .and_then(serde_json::Value::as_str);
                if schema_version != Some(SCHEMA_VERSION as u64)
                    || !matches!(status, Some("generated" | "converted"))
                {
                    return Err(universal_project::ProjectError::Scan(format!(
                        "history manifest has an unsupported schema or missing operation/status: {}",
                        manifest_path.display()
                    ))
                    .into());
                }
                let operation = operation
                    .filter(|operation| !operation.is_empty())
                    .ok_or_else(|| {
                        universal_project::ProjectError::Scan(format!(
                            "history manifest is missing its operation: {}",
                            manifest_path.display()
                        ))
                    })?;
                let modified = metadata.modified()?;
                let modified_at_unix_seconds = match modified.duration_since(UNIX_EPOCH) {
                    Ok(duration) => duration.as_secs().min(i64::MAX as u64) as i64,
                    Err(error) => -(error.duration().as_secs().min(i64::MAX as u64) as i64),
                };
                let destination = manifest_path.parent().ok_or_else(|| {
                    universal_project::ProjectError::Scan(format!(
                        "history manifest has no parent directory: {}",
                        manifest_path.display()
                    ))
                })?;
                history.push(HistoryEntry {
                    destination: destination.to_path_buf(),
                    operation: operation.to_string(),
                    project_name: manifest
                        .get("project_name")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string),
                    target: manifest
                        .get("target")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string),
                    source_fingerprint: manifest
                        .get("source_fingerprint")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string),
                    config_fingerprint: manifest
                        .get("config_fingerprint")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string),
                    build_status: manifest
                        .get("build_status")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string),
                    test_status: manifest
                        .get("test_status")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string),
                    has_report: destination.join("universal-report.md").is_file(),
                    modified_at_unix_seconds,
                });
            }
        }
        history.sort_by(|left, right| {
            right
                .modified_at_unix_seconds
                .cmp(&left.modified_at_unix_seconds)
                .then_with(|| left.destination.cmp(&right.destination))
        });
        Ok(history)
    }

    pub fn restore_backup(
        &self,
        backup: &Path,
        destination: &Path,
        confirmation: &str,
    ) -> Result<(), ApplicationError> {
        if confirmation != "UNIVERSAL-RESTORE-CONFIRMED" {
            return Err(ApplicationError::UnsafeOutput(
                "destructive restore requires the exact typed confirmation UNIVERSAL-RESTORE-CONFIRMED"
                    .to_string(),
            ));
        }
        if !backup.is_dir() {
            return Err(ApplicationError::UnsafeOutput(format!(
                "backup does not exist or is not a directory: {}",
                backup.display()
            )));
        }
        let backup = backup.canonicalize()?;
        let name = backup
            .file_name()
            .ok_or_else(|| ApplicationError::UnsafeOutput("backup has no name".to_string()))?
            .to_string_lossy();
        if !name.starts_with(".universal-backup-") {
            return Err(ApplicationError::UnsafeOutput(
                "restore target is not a UNIVERSAL backup".to_string(),
            ));
        }
        let parent = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .canonicalize()?;
        if backup.parent() != Some(parent.as_path()) {
            return Err(ApplicationError::UnsafeOutput(
                "backup must be a sibling of the restore destination".to_string(),
            ));
        }
        let destination_name = destination.file_name().ok_or_else(|| {
            ApplicationError::UnsafeOutput("destination must have a name".to_string())
        })?;
        let destination = parent.join(destination_name);
        let removed = if destination.exists() {
            let nonce = unique_operation_nonce();
            Some(parent.join(format!(
                ".universal-restore-replaced-{}-{nonce}",
                std::process::id()
            )))
        } else {
            None
        };
        let journal = TransactionJournal::begin(
            &parent,
            "restore-backup",
            &destination,
            removed.as_deref(),
            Some(&backup),
        )?;
        if let Some(removed) = &removed {
            fs::rename(&destination, removed)?;
            journal.advance("destination-moved")?;
            if let Err(error) = fs::rename(&backup, &destination) {
                let _ = fs::rename(removed, &destination);
                journal.commit()?;
                return Err(ApplicationError::Io(error));
            }
            journal.advance("published")?;
            journal.commit()?;
            let _ = fs::remove_dir_all(removed);
        } else {
            if let Err(error) = fs::rename(&backup, &destination) {
                journal.commit()?;
                return Err(ApplicationError::Io(error));
            }
            journal.advance("published")?;
            journal.commit()?;
        }
        Ok(())
    }

    fn generate_scaffold(
        &self,
        spec: &ArchitectureSpec,
        staging: &Path,
        destination: &Path,
        has_frontend: bool,
        has_backend: bool,
    ) -> Result<Envelope<ScaffoldResult>, ApplicationError> {
        let mut files = Vec::new();
        let request = ScaffoldRequest {
            project_name: spec.project_name.clone(),
        };
        if has_frontend {
            let generated = generate_with_backend(&ReactScaffoldBackend::default(), &request)
                .map_err(|error| ApplicationError::Unsupported(error.to_string()))?;
            for file in generated {
                let path = staging.join(&file.relative_path);
                fs::create_dir_all(path.parent().ok_or_else(|| {
                    ApplicationError::UnsafeOutput("generated path has no parent".to_string())
                })?)?;
                write_file(&path, &file.contents)?;
                files.push(file.relative_path);
            }
        }
        if has_backend {
            let generated = generate_with_backend(&FastApiScaffoldBackend::default(), &request)
                .map_err(|error| ApplicationError::Unsupported(error.to_string()))?;
            for file in generated {
                let path = staging.join(&file.relative_path);
                fs::create_dir_all(path.parent().ok_or_else(|| {
                    ApplicationError::UnsafeOutput("generated path has no parent".to_string())
                })?)?;
                write_file(&path, &file.contents)?;
                files.push(file.relative_path);
            }
        }
        let readme = format!(
            "# {}\n\nGenerated by UNIVERSAL as a deterministic scaffold.\n\nThis scaffold does not contain or translate any existing business logic.\n",
            spec.project_name
        );
        write_file(&staging.join("README.md"), &readme)?;
        files.push("README.md".to_string());

        let spec_json = serde_json::to_vec(spec)
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?;
        let spec_fingerprint = hex::encode(Sha256::digest(&spec_json));
        let manifest = serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "status": "generated",
            "operation": "scaffold",
            "project_name": spec.project_name,
            "config_fingerprint": spec_fingerprint,
            "source_fingerprint": null,
            "source_identity": "not-analyzed",
            "files": files,
            "build_status": "not-run",
            "test_status": "not-run",
            "validation": "No build or test command was run.",
            "warnings": ["Existing source logic was not translated."]
        });
        write_file(
            &staging.join("universal.manifest.json"),
            &serde_json::to_string_pretty(&manifest)
                .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        )?;
        write_file(
            &staging.join("diagnostics.json"),
            &serde_json::to_string_pretty(&serde_json::json!([{
                "code": "scaffold-only",
                "severity": "warning",
                "stage": "generation",
                "message": "Existing source logic was not translated.",
                "remediation": "Use a documented semantic conversion plugin."
            }]))
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        )?;
        write_file(
            &staging.join("provenance.json"),
            &serde_json::to_string_pretty(&serde_json::json!({
                "schema_version": SCHEMA_VERSION,
                "operation": "scaffold",
                "plugin": "universal-builtin-scaffold",
                "plugin_version": env!("CARGO_PKG_VERSION"),
                "config_fingerprint": spec_fingerprint,
                "source_fingerprint": null,
                "source_mapping": [],
                "generated_files": files,
                "unsupported_features": [
                    "source AST",
                    "symbol graph",
                    "source semantics",
                    "source lowering"
                ]
            }))
            .map_err(|error| ApplicationError::UnsafeOutput(error.to_string()))?,
        )?;
        let report = format!(
            "# UNIVERSAL Conversion Report\n\n- Operation: scaffold\n- Project: {}\n- Build status: not-run\n- Test status: not-run\n- Source translation: not performed\n\n## Unsupported\n\n- Source AST, symbol graph, semantics, and lowering are not implemented.\n",
            spec.project_name
        );
        write_file(&staging.join("universal-report.md"), &report)?;
        files.extend([
            "universal.manifest.json".to_string(),
            "diagnostics.json".to_string(),
            "provenance.json".to_string(),
            "universal-report.md".to_string(),
        ]);

        let fingerprint = file_fingerprint(staging)?;
        Ok(Envelope {
            ok: true,
            status: "generated".to_string(),
            request_id: None,
            data: ScaffoldResult {
                schema_version: SCHEMA_VERSION,
                destination: destination.to_string_lossy().to_string(),
                files,
                output_fingerprint: fingerprint,
                build_status: "not-validated".to_string(),
            },
            diagnostics: vec![Diagnostic {
                code: "scaffold-only".to_string(),
                severity: Severity::Warning,
                stage: "generation".to_string(),
                message: "This is a project scaffold; existing source logic was not translated."
                    .to_string(),
                remediation: None,
            }],
            next_actions: vec![
                "run target toolchains explicitly to validate the generated project".to_string(),
            ],
        })
    }
}

fn write_file(path: &Path, content: &str) -> Result<(), ApplicationError> {
    fs::write(path, content)?;
    Ok(())
}

/// Process-unique nonce for staging and backup directory names.
///
/// Wall-clock nanoseconds can repeat for concurrent operations on platforms
/// with coarse timers, so a process-wide counter disambiguates them.
fn unique_operation_nonce() -> u128 {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    nanos
        .wrapping_mul(1_000)
        .wrapping_add(COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed) as u128)
}

fn is_ignored_history_directory(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | ".universal-cache"
            | "node_modules"
            | "target"
            | "dist"
            | "build"
            | ".venv"
            | "__pycache__"
            | ".pytest_cache"
    ) || name.starts_with(".universal-backup-")
        || name.starts_with(".universal-staging-")
        || name.starts_with(".universal-dto-staging-")
}

fn project_slug(name: &str) -> String {
    let mut slug = String::new();
    let mut needs_separator = false;
    for character in name.chars() {
        if character.is_ascii_alphanumeric() {
            if needs_separator && !slug.is_empty() {
                slug.push('-');
            }
            slug.push(character.to_ascii_lowercase());
            needs_separator = false;
        } else {
            needs_separator = true;
        }
    }
    if slug.is_empty() {
        "universal-project".to_string()
    } else {
        slug
    }
}

#[derive(Debug, Clone)]
pub struct HistoryEntry {
    pub destination: PathBuf,
    pub operation: String,
    pub project_name: Option<String>,
    pub target: Option<String>,
    pub source_fingerprint: Option<String>,
    pub config_fingerprint: Option<String>,
    pub build_status: Option<String>,
    pub test_status: Option<String>,
    pub has_report: bool,
    pub modified_at_unix_seconds: i64,
}

impl Serialize for HistoryEntry {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("HistoryEntry", 10)?;
        state.serialize_field("destination", &self.destination)?;
        state.serialize_field("operation", &self.operation)?;
        state.serialize_field("project_name", &self.project_name)?;
        state.serialize_field("target", &self.target)?;
        state.serialize_field("source_fingerprint", &self.source_fingerprint)?;
        state.serialize_field("config_fingerprint", &self.config_fingerprint)?;
        state.serialize_field("build_status", &self.build_status)?;
        state.serialize_field("test_status", &self.test_status)?;
        state.serialize_field("has_report", &self.has_report)?;
        state.serialize_field("modified_at_unix_seconds", &self.modified_at_unix_seconds)?;
        state.end()
    }
}

#[derive(Debug, Clone)]
pub struct DtoConversionResult {
    pub schema_version: u32,
    pub destination: String,
    pub source_fingerprint: String,
    pub config_fingerprint: String,
    pub output_fingerprint: String,
    pub target: String,
    pub dtos: Vec<TypeScriptDto>,
    pub files: Vec<String>,
    pub parse_cache_status: String,
    pub generation_cache_status: String,
    pub cache_environment: CacheEnvironment,
    pub build_status: String,
    pub test_status: String,
}

impl Serialize for DtoConversionResult {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("DtoConversionResult", 13)?;
        state.serialize_field("schema_version", &self.schema_version)?;
        state.serialize_field("destination", &self.destination)?;
        state.serialize_field("source_fingerprint", &self.source_fingerprint)?;
        state.serialize_field("config_fingerprint", &self.config_fingerprint)?;
        state.serialize_field("output_fingerprint", &self.output_fingerprint)?;
        state.serialize_field("target", &self.target)?;
        state.serialize_field("dtos", &self.dtos)?;
        state.serialize_field("files", &self.files)?;
        state.serialize_field("parse_cache_status", &self.parse_cache_status)?;
        state.serialize_field("generation_cache_status", &self.generation_cache_status)?;
        state.serialize_field("cache_environment", &self.cache_environment)?;
        state.serialize_field("build_status", &self.build_status)?;
        state.serialize_field("test_status", &self.test_status)?;
        state.end()
    }
}

#[derive(Debug, Clone)]
pub struct ScaffoldResult {
    pub schema_version: u32,
    pub destination: String,
    pub files: Vec<String>,
    pub output_fingerprint: String,
    pub build_status: String,
}

impl Serialize for ScaffoldResult {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("ScaffoldResult", 5)?;
        state.serialize_field("schema_version", &self.schema_version)?;
        state.serialize_field("destination", &self.destination)?;
        state.serialize_field("files", &self.files)?;
        state.serialize_field("output_fingerprint", &self.output_fingerprint)?;
        state.serialize_field("build_status", &self.build_status)?;
        state.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    use universal_core::TargetSpec;

    static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let counter = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("universal-app-test-{nonce}-{counter}"));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn scaffold_spec(name: &str) -> ArchitectureSpec {
        ArchitectureSpec {
            schema_version: 1,
            project_name: name.to_string(),
            mode: "scaffold".to_string(),
            targets: BTreeMap::from([(
                "frontend".to_string(),
                TargetSpec {
                    language: "typescript".to_string(),
                    framework: Some("react".to_string()),
                    platform: Some("web".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        }
    }

    #[test]
    fn scaffold_publishes_complete_output_and_escapes_generated_json() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("keep.txt"), "unchanged").unwrap();
        let output = root.join("generated");
        let app = UniversalApplication;
        let result = app
            .scaffold(&scaffold_spec("test\"project"), &output)
            .unwrap();

        assert!(output.join("frontend/package.json").is_file());
        assert_eq!(
            fs::read_to_string(source.join("keep.txt")).unwrap(),
            "unchanged"
        );
        assert!(serde_json::from_str::<serde_json::Value>(
            &fs::read_to_string(output.join("frontend/package.json")).unwrap()
        )
        .is_ok());
        for report in [
            "universal.manifest.json",
            "diagnostics.json",
            "provenance.json",
            "universal-report.md",
        ] {
            assert!(output.join(report).is_file(), "{report} was not generated");
        }
        assert_eq!(result.data.build_status, "not-validated");
        assert!(result.data.output_fingerprint.len() == 64);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn combined_scaffold_generates_every_selected_target() {
        let root = temp_dir();
        let mut spec = scaffold_spec("full-stack");
        spec.targets.insert(
            "backend".to_string(),
            TargetSpec {
                language: "python".to_string(),
                framework: Some("fastapi".to_string()),
                platform: Some("server".to_string()),
            },
        );
        let output = root.join("combined");

        let result = UniversalApplication.scaffold(&spec, &output).unwrap();

        for path in [
            "frontend/package.json",
            "frontend/tsconfig.json",
            "frontend/src/main.tsx",
            "backend/pyproject.toml",
            "backend/main.py",
            "README.md",
        ] {
            assert!(
                output.join(path).is_file(),
                "missing selected output {path}"
            );
            assert!(result.data.files.iter().any(|file| file == path));
        }
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(output.join("universal.manifest.json")).unwrap())
                .unwrap();
        for file in manifest["files"].as_array().unwrap() {
            let file = file.as_str().unwrap();
            assert!(
                output.join(file).is_file(),
                "manifest output missing: {file}"
            );
        }
        assert!(result.data.files.len() > manifest["files"].as_array().unwrap().len());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_reads_persistent_manifests_and_skips_build_outputs() {
        let root = temp_dir();
        let output = root.join("generated");
        UniversalApplication
            .scaffold(&scaffold_spec("history-sample"), &output)
            .unwrap();
        let ignored = root.join("target").join("example");
        fs::create_dir_all(&ignored).unwrap();
        fs::write(
            ignored.join("universal.manifest.json"),
            r#"{"schema_version":1,"status":"generated","operation":"ignored"}"#,
        )
        .unwrap();

        let history = UniversalApplication.list_history(&root).unwrap();

        assert_eq!(history.len(), 1);
        assert_eq!(history[0].destination, output.canonicalize().unwrap());
        assert_eq!(history[0].operation, "scaffold");
        assert_eq!(history[0].project_name.as_deref(), Some("history-sample"));
        assert_eq!(history[0].build_status.as_deref(), Some("not-run"));
        assert!(history[0].has_report);
        assert!(history[0].modified_at_unix_seconds > 0);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_reports_malformed_manifests_instead_of_skipping_them() {
        let root = temp_dir();
        let report_dir = root.join("broken");
        fs::create_dir_all(&report_dir).unwrap();
        fs::write(report_dir.join("universal.manifest.json"), "{not-json").unwrap();

        let result = UniversalApplication.list_history(&root);

        assert!(matches!(
            result,
            Err(ApplicationError::Project(
                universal_project::ProjectError::Scan(_)
            ))
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_includes_dto_conversion_target_and_fingerprints() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface User { name: string; }",
        )
        .unwrap();
        let output = root.join("converted");
        UniversalApplication
            .convert_typescript_dtos(&source, "history-sample", &output, DtoTarget::Rust)
            .unwrap();

        let history = UniversalApplication.list_history(&root).unwrap();

        assert_eq!(history.len(), 1);
        assert_eq!(history[0].operation, "typescript-interface-to-rust-struct");
        assert_eq!(history[0].target.as_deref(), Some("rust-struct"));
        assert_eq!(history[0].build_status.as_deref(), Some("not-run"));
        assert_eq!(history[0].source_fingerprint.as_deref().unwrap().len(), 64);
        assert_eq!(history[0].config_fingerprint.as_deref().unwrap().len(), 64);
        assert!(history[0].has_report);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn scaffold_never_overwrites_existing_destination() {
        let root = temp_dir();
        let output = root.join("existing");
        fs::create_dir(&output).unwrap();
        fs::write(output.join("keep.txt"), "keep").unwrap();
        let error = UniversalApplication
            .scaffold(&scaffold_spec("sample"), &output)
            .unwrap_err();

        assert!(matches!(error, ApplicationError::UnsafeOutput(_)));
        assert_eq!(fs::read_to_string(output.join("keep.txt")).unwrap(), "keep");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn creates_stable_scaffold_ir_plan() {
        let root = temp_dir();
        fs::write(root.join("sample.rs"), "fn main() {}").unwrap();
        let spec = scaffold_spec("sample");
        let app = UniversalApplication;

        let first = app.create_plan(&root, &spec).unwrap();
        let second = app.create_plan(&root, &spec).unwrap();

        assert_eq!(first.data.plan_id, second.data.plan_id);
        assert_eq!(second.data.cache_status, "hit");
        let cache_root = std::env::temp_dir()
            .join(".universal-cache")
            .join("v1")
            .join(&first.data.plan_id);
        fs::write(cache_root.join("plan.json"), "{}").unwrap();
        let refreshed = app.create_plan(&root, &spec).unwrap();
        assert_eq!(refreshed.data.cache_status, "miss");
        assert!(refreshed
            .data
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "cache-invalidated"));
        assert_eq!(first.data.ir.nodes.len(), 1);
        assert_eq!(first.data.ir.nodes[0].kind, "frontend-scaffold");
        assert_eq!(first.data.compatibility, "scaffold-supported");
        assert!(first
            .data
            .ir
            .unsupported_features
            .iter()
            .any(|feature| feature.contains("symbol graph")));

        fs::write(
            root.join("sample.rs"),
            "fn main() { println!(\"changed\"); }",
        )
        .unwrap();
        let changed = app.create_plan(&root, &spec).unwrap();
        assert_ne!(changed.data.plan_id, first.data.plan_id);
        assert_eq!(changed.data.cache_status, "miss");
        let changed_cache_root = std::env::temp_dir()
            .join(".universal-cache")
            .join("v1")
            .join(&changed.data.plan_id);

        fs::remove_dir_all(cache_root).unwrap();
        fs::remove_dir_all(changed_cache_root).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn plan_cache_key_changes_when_plugin_manifest_changes() {
        let manifest = ReactScaffoldBackend::default().manifest;
        let original_fingerprint =
            fingerprint_plugin_manifests(std::slice::from_ref(&manifest)).unwrap();
        let original_id = deterministic_plan_id("source", "spec", &original_fingerprint);
        let mut changed_manifest = manifest;
        changed_manifest.version.push_str("-changed");
        let changed_fingerprint = fingerprint_plugin_manifests(&[changed_manifest]).unwrap();
        let changed_id = deterministic_plan_id("source", "spec", &changed_fingerprint);

        assert_ne!(original_fingerprint, changed_fingerprint);
        assert_ne!(original_id, changed_id);
        assert_eq!(
            original_id,
            deterministic_plan_id("source", "spec", &original_fingerprint)
        );
    }

    #[test]
    fn creates_partial_conversion_plan_for_supported_dto_pair() {
        let root = temp_dir();
        fs::write(
            root.join("models.ts"),
            "export interface User { id: string; }",
        )
        .unwrap();
        let spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "dto".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "python".to_string(),
                    framework: Some("pydantic".to_string()),
                    platform: Some("server".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };

        let plan = UniversalApplication.create_plan(&root, &spec).unwrap();

        assert_eq!(plan.data.mode, "convert");
        assert_eq!(plan.data.compatibility, "partial");
        assert_eq!(plan.data.ir.nodes[0].kind, "typescript-dto-lowering");
        assert_eq!(plan.data.ir.nodes[0].status, "partial");
        assert!(plan.data.ir.source.contains("validated-typescript-dto"));
        let semantic_ir = plan.data.semantic_ir.as_ref().unwrap();
        assert!(semantic_ir.validate().is_valid());
        let serialized_plan = serde_json::to_value(&plan.data).unwrap();
        assert_eq!(
            serialized_plan["semantic_ir"]["metadata"]["source_language"],
            "typescript"
        );
        assert!(plan.data.ir.unsupported_features[0].contains("outside exported"));
        assert!(plan
            .data
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "partial-conversion"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn conversion_plan_reports_semantic_ir_gaps_for_unsupported_dto_types() {
        let root = temp_dir();
        fs::write(
            root.join("models.ts"),
            "export interface User { metadata: Record<string, string>; }",
        )
        .unwrap();
        let spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "dto".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "python".to_string(),
                    framework: Some("pydantic".to_string()),
                    platform: Some("server".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };

        let plan = UniversalApplication.create_plan(&root, &spec).unwrap();

        assert!(plan.data.semantic_ir.is_none());
        assert!(plan.data.ir.unsupported_features.iter().any(|feature| {
            feature.contains("semantic IR unavailable")
                && feature.contains("unsupported TypeScript type")
        }));
        assert!(plan
            .data
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "semantic-ir-unavailable"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn accepts_and_plans_rust_dto_conversion_specs() {
        let root = temp_dir();
        fs::write(
            root.join("models.ts"),
            "export interface User { id: string; }",
        )
        .unwrap();
        let spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "rust-dto".to_string(),
            mode: "convert".to_string(),
            targets: std::collections::BTreeMap::from([(
                "backend".to_string(),
                universal_core::TargetSpec {
                    language: "rust".to_string(),
                    framework: None,
                    platform: Some("library".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };
        let app = UniversalApplication;

        assert_eq!(DtoTarget::from_spec(&spec), Some(DtoTarget::Rust));
        app.validate_conversion_spec(&spec).unwrap();
        let plan = app.create_plan(&root, &spec).unwrap();
        assert_eq!(plan.data.compatibility, "partial");
        assert_eq!(plan.data.ir.nodes[0].language.as_deref(), Some("rust"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replacement_requires_confirmation_and_can_restore_backup() {
        let root = temp_dir();
        let destination = root.join("existing");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("keep.txt"), "original").unwrap();
        let app = UniversalApplication;
        let spec = scaffold_spec("replacement");

        let error = app
            .replace_scaffold(&spec, &destination, "wrong")
            .unwrap_err();
        assert!(matches!(error, ApplicationError::UnsafeOutput(_)));
        assert_eq!(
            fs::read_to_string(destination.join("keep.txt")).unwrap(),
            "original"
        );

        app.replace_scaffold(&spec, &destination, "UNIVERSAL-REPLACE-CONFIRMED")
            .unwrap();
        assert!(destination.join("frontend/package.json").is_file());
        let backups = app.list_backups(&root).unwrap();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read_to_string(destination.join("keep.txt")).ok(), None);

        app.restore_backup(&backups[0], &destination, "UNIVERSAL-RESTORE-CONFIRMED")
            .unwrap();
        assert_eq!(
            fs::read_to_string(destination.join("keep.txt")).unwrap(),
            "original"
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn typescript_frontend_parses_snapshots_for_existing_dto_backends() {
        let frontend = TypeScriptDtoFrontend::default();
        validate_manifest(frontend.manifest()).unwrap();
        assert!(UniversalApplication
            .list_plugins()
            .iter()
            .any(|plugin| plugin.id == frontend.manifest.id));
        let snapshot = ProjectSnapshot {
            files: vec![
                universal_plugin_api::SourceFile {
                    path: "src/models.ts".to_string(),
                    contents: "export interface User { name: string; active?: boolean; nickname: string | null; }".to_string(),
                },
                universal_plugin_api::SourceFile {
                    path: "README.md".to_string(),
                    contents: "not TypeScript".to_string(),
                },
            ],
        };

        let ir = frontend.parse(&snapshot).unwrap();
        assert_eq!(ir.modules.len(), 1);
        assert_eq!(ir.modules[0].declarations.len(), 1);
        assert_eq!(ir.modules[0].declarations[0].name, "User");
        let DeclarationKind::Type(TypeDeclaration {
            definition: TypeDefinition::Struct { fields },
        }) = &ir.modules[0].declarations[0].kind
        else {
            panic!("TypeScript DTO frontend should emit struct declarations");
        };
        assert_eq!(fields.len(), 3);
        assert_eq!(ir.modules[0].span.source_id, "src/models.ts");
        assert_eq!(fields[0].span.source_id, "src/models.ts");
        assert!(fields[1].optional);
        assert!(!fields[2].optional);
        assert!(matches!(&fields[2].ty.kind, TypeRefKind::Optional(_)));
        assert!(ir.validate().is_valid());
        let generated = generate_with_backend(&PydanticDtoBackend::default(), &ir).unwrap();
        assert!(generated[0].contents.contains("class User(BaseModel):"));
        assert!(generated[0].contents.contains("active: bool | None = None"));
        assert!(generated[0].contents.contains("nickname: str | None\n"));
    }

    #[test]
    fn typescript_frontend_rejects_unsafe_paths_and_syntax_errors() {
        let frontend = TypeScriptDtoFrontend::default();
        for path in ["../models.ts", "C:\\models.ts"] {
            let result = frontend.parse(&ProjectSnapshot {
                files: vec![universal_plugin_api::SourceFile {
                    path: path.to_string(),
                    contents: "export interface User {}".to_string(),
                }],
            });
            assert!(
                matches!(result, Err(PluginError::InvalidInput(_))),
                "{path}"
            );
        }

        let duplicate = frontend.parse(&ProjectSnapshot {
            files: vec![
                universal_plugin_api::SourceFile {
                    path: "models.ts".to_string(),
                    contents: "export interface User {}".to_string(),
                },
                universal_plugin_api::SourceFile {
                    path: "MODELS.ts".to_string(),
                    contents: "export interface Account {}".to_string(),
                },
            ],
        });
        assert!(matches!(duplicate, Err(PluginError::InvalidInput(_))));

        let result = frontend.parse(&ProjectSnapshot {
            files: vec![universal_plugin_api::SourceFile {
                path: "models.ts".to_string(),
                contents: "export interface User { name: string".to_string(),
            }],
        });
        assert!(matches!(result, Err(PluginError::Failed(_))));
    }

    #[test]
    fn typescript_frontend_blocks_unsupported_types_before_ir_emission() {
        let frontend = TypeScriptDtoFrontend::default();
        let result = frontend.parse(&ProjectSnapshot {
            files: vec![universal_plugin_api::SourceFile {
                path: "models.ts".to_string(),
                contents: "export interface User { metadata: Record<string, string>; }".to_string(),
            }],
        });

        assert!(matches!(result, Err(PluginError::Unsupported(_))));
    }

    #[test]
    fn converts_supported_typescript_interfaces_to_pydantic_dtos() {
        let root = temp_dir();
        fs::write(
            root.join("models.ts"),
            r#"export interface User {
  id: number;
  name: string;
  active?: boolean;
  tags: string[];
  required_nullable: string | null;
}"#,
        )
        .unwrap();
        let output = root.join("converted");
        let source_fingerprint = file_fingerprint(&root).unwrap();

        let result = UniversalApplication
            .convert_typescript_dtos(&root, "dto-app", &output, DtoTarget::Pydantic)
            .unwrap();

        assert_eq!(result.data.dtos.len(), 1);
        assert_eq!(result.data.target, "python-pydantic");
        assert!(output.join("backend/models.py").is_file());
        let models = fs::read_to_string(output.join("backend/models.py")).unwrap();
        assert!(models.contains("class User(BaseModel):"));
        assert!(models.contains("id: float"));
        assert!(models.contains("active: bool | None = None"));
        assert!(models.contains("tags: list[str]"));
        assert!(models.contains("required_nullable: str | None\n"));
        assert!(!models.contains("required_nullable: str | None = None"));
        assert_eq!(result.data.build_status, "not-run");
        assert_eq!(result.data.source_fingerprint.len(), 64);
        assert_eq!(result.data.config_fingerprint.len(), 64);
        assert_eq!(result.data.output_fingerprint.len(), 64);
        assert_eq!(result.data.source_fingerprint, source_fingerprint);
        for report in [
            "universal.manifest.json",
            "diagnostics.json",
            "provenance.json",
            "universal-report.md",
        ] {
            assert!(output.join(report).is_file());
        }

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn converts_supported_typescript_interfaces_to_compilable_rust_structs() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface User { type: string; true: boolean; false: boolean; score?: number; flags: boolean[]; age: number | null; }",
        )
        .unwrap();
        let output = root.join("rust-output");

        let result = UniversalApplication
            .convert_typescript_dtos(&source, "dto-app", &output, DtoTarget::Rust)
            .unwrap();

        assert_eq!(result.data.target, "rust-struct");
        assert!(output.join("backend/models.rs").is_file());
        assert!(!output.join("backend/pyproject.toml").exists());
        let generated = fs::read_to_string(output.join("backend/models.rs")).unwrap();
        assert!(generated.contains("pub struct User"));
        assert!(generated.contains("pub r#type: String"));
        assert!(generated.contains("pub r#true: bool"));
        assert!(generated.contains("pub r#false: bool"));
        assert!(generated.contains("pub score: Option<f64>"));
        assert!(generated.contains("pub flags: Vec<bool>"));
        assert!(generated.contains("pub age: Option<f64>"));

        let compile = std::process::Command::new("rustc")
            .arg("--edition=2021")
            .arg("--crate-type=lib")
            .arg("--emit=metadata")
            .arg("--crate-name=dto_models")
            .arg("--out-dir")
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

    #[test]
    fn pydantic_dto_handles_python_keywords_without_changing_the_wire_contract() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface Switch { class: string; from: number; lambda?: boolean; }",
        )
        .unwrap();
        let output = root.join("python-output");
        UniversalApplication
            .convert_typescript_dtos(&source, "dto-app", &output, DtoTarget::Pydantic)
            .unwrap();
        let generated = fs::read_to_string(output.join("backend/models.py")).unwrap();
        assert!(
            generated.contains("from pydantic import BaseModel, ConfigDict, Field"),
            "{generated}"
        );
        assert!(
            generated.contains("class Switch(BaseModel):"),
            "{generated}"
        );
        assert!(
            generated.contains("model_config = ConfigDict(populate_by_name=True)"),
            "{generated}"
        );
        assert!(
            generated.contains("class_: str = Field(alias=\"class\")"),
            "{generated}"
        );
        assert!(
            generated.contains("from_: float = Field(alias=\"from\")"),
            "{generated}"
        );
        assert!(
            generated.contains("lambda_: bool | None = Field(alias=\"lambda\", default=None)"),
            "{generated}"
        );
        assert!(generated.contains("Switch.model_rebuild()"), "{generated}");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pydantic_dto_refuses_fields_that_shadow_model_attributes() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface Bad { model_config: string; }",
        )
        .unwrap();
        let output = root.join("python-output");
        let error = UniversalApplication
            .convert_typescript_dtos(&source, "dto-app", &output, DtoTarget::Pydantic)
            .unwrap_err();
        assert!(error.to_string().contains("model_config"), "{error}");
        assert!(!output.exists());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn converts_references_between_exported_dto_interfaces() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface Profile { name: string; } export interface User { profile: Profile; friends: Array<Profile>; children: User[]; }",
        )
        .unwrap();

        let rust_output = root.join("rust-output");
        UniversalApplication
            .convert_typescript_dtos(&source, "dto-app", &rust_output, DtoTarget::Rust)
            .unwrap();
        let generated_rust = fs::read_to_string(rust_output.join("backend/models.rs")).unwrap();
        assert!(generated_rust.contains("pub profile: Profile"));
        assert!(generated_rust.contains("pub friends: Vec<Profile>"));
        assert!(generated_rust.contains("pub children: Vec<User>"));
        let compile = std::process::Command::new("rustc")
            .arg("--edition=2021")
            .arg("--crate-type=lib")
            .arg("--emit=metadata")
            .arg("--crate-name=nested_dto_models")
            .arg("--out-dir")
            .arg(&root)
            .arg(rust_output.join("backend/models.rs"))
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "generated nested Rust DTOs did not compile: {}",
            String::from_utf8_lossy(&compile.stderr)
        );

        let python_output = root.join("python-output");
        UniversalApplication
            .convert_typescript_dtos(&source, "dto-app", &python_output, DtoTarget::Pydantic)
            .unwrap();
        let generated_python = fs::read_to_string(python_output.join("backend/models.py")).unwrap();
        assert!(generated_python.contains("from __future__ import annotations"));
        assert!(generated_python.contains("profile: Profile"));
        assert!(generated_python.contains("friends: list[Profile]"));
        assert!(generated_python.contains("children: list[User]"));
        assert!(generated_python.contains("User.model_rebuild()"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_unresolved_and_recursive_rust_dto_references_with_plan_gaps() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface User { profile: MissingProfile; }",
        )
        .unwrap();
        let output = root.join("unresolved-output");
        let unresolved = UniversalApplication.convert_typescript_dtos(
            &source,
            "dto-app",
            &output,
            DtoTarget::Rust,
        );
        assert!(matches!(
            unresolved,
            Err(ApplicationError::Unsupported(message))
                if message.contains("unresolved TypeScript DTO type `MissingProfile`")
        ));
        assert!(!output.exists());

        fs::write(
            source.join("models.ts"),
            "import type { Profile as UserProfile } from \"./profile\"; export interface User { profile: UserProfile; }",
        )
        .unwrap();
        fs::write(
            source.join("profile.ts"),
            "export interface Profile { name: string; }",
        )
        .unwrap();
        let imported_output = root.join("imported-output");
        UniversalApplication
            .convert_typescript_dtos(&source, "dto-app", &imported_output, DtoTarget::Rust)
            .unwrap();
        let generated = fs::read_to_string(imported_output.join("backend/models.rs")).unwrap();
        assert!(generated.contains("pub profile: Profile"));
        let compile = std::process::Command::new("rustc")
            .arg("--edition=2021")
            .arg("--crate-type=lib")
            .arg("--emit=metadata")
            .arg("--crate-name=imported_dto_models")
            .arg("--out-dir")
            .arg(&root)
            .arg(imported_output.join("backend/models.rs"))
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "generated imported Rust DTOs did not compile: {}",
            String::from_utf8_lossy(&compile.stderr)
        );
        fs::remove_dir_all(imported_output).unwrap();

        let python_output = root.join("imported-python-output");
        UniversalApplication
            .convert_typescript_dtos(&source, "dto-app", &python_output, DtoTarget::Pydantic)
            .unwrap();
        let generated_python = fs::read_to_string(python_output.join("backend/models.py")).unwrap();
        assert!(generated_python.contains("profile: Profile"));
        assert!(generated_python.contains("User.model_rebuild()"));
        fs::remove_dir_all(python_output).unwrap();

        fs::write(
            source.join("models.ts"),
            "export interface User { profile: Profile; }",
        )
        .unwrap();
        let cross_file = UniversalApplication.convert_typescript_dtos(
            &source,
            "dto-app",
            &output,
            DtoTarget::Rust,
        );
        assert!(matches!(
            cross_file,
            Err(ApplicationError::Unsupported(message))
                if message.contains("requires a named relative import")
        ));
        assert!(!output.exists());

        fs::write(
            source.join("models.ts"),
            "import type { Profile } from \"profile-package\"; export interface User { profile: Profile; }",
        )
        .unwrap();
        let package_import = UniversalApplication.convert_typescript_dtos(
            &source,
            "dto-app",
            &output,
            DtoTarget::Rust,
        );
        assert!(matches!(
            package_import,
            Err(ApplicationError::Unsupported(message))
                if message.contains("not a resolvable relative source file")
        ));
        assert!(!output.exists());

        fs::write(source.join("profile.tsx"), "export const other = 1;").unwrap();
        fs::write(
            source.join("models.ts"),
            "import type { Profile } from \"./profile\"; export interface User { profile: Profile; }",
        )
        .unwrap();
        let ambiguous_import = UniversalApplication.convert_typescript_dtos(
            &source,
            "dto-app",
            &output,
            DtoTarget::Rust,
        );
        assert!(matches!(
            ambiguous_import,
            Err(ApplicationError::Unsupported(message))
                if message.contains("not a resolvable relative source file")
        ));
        assert!(!output.exists());
        fs::remove_file(source.join("profile.ts")).unwrap();
        fs::remove_file(source.join("profile.tsx")).unwrap();

        fs::write(
            source.join("models.ts"),
            "export interface User { profile: Profile; } export interface Profile { owner: User; }",
        )
        .unwrap();
        let spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "dto".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "rust".to_string(),
                    framework: None,
                    platform: Some("library".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };
        let plan = UniversalApplication.create_plan(&source, &spec).unwrap();
        assert!(plan
            .data
            .semantic_ir
            .as_ref()
            .unwrap()
            .validate()
            .is_valid());
        assert!(plan
            .data
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "target-compatibility-gap"));

        let recursive_output = root.join("recursive-output");
        let recursive = UniversalApplication.convert_typescript_dtos(
            &source,
            "dto-app",
            &recursive_output,
            DtoTarget::Rust,
        );
        assert!(matches!(
            recursive,
            Err(ApplicationError::Unsupported(message))
                if message.contains("recursive DTO type cycles")
        ));
        assert!(!recursive_output.exists());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn converts_one_typescript_snapshot_to_multiple_targets_in_one_report() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface User { id: string; }",
        )
        .unwrap();
        let output = root.join("multi-output");
        let spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "multi-dto".to_string(),
            mode: "convert".to_string(),
            targets: std::collections::BTreeMap::from([
                (
                    "backend".to_string(),
                    universal_core::TargetSpec {
                        language: "python".to_string(),
                        framework: Some("pydantic".to_string()),
                        platform: Some("server".to_string()),
                    },
                ),
                (
                    "shared".to_string(),
                    universal_core::TargetSpec {
                        language: "rust".to_string(),
                        framework: None,
                        platform: Some("library".to_string()),
                    },
                ),
            ]),
            output_strategy: "new-directory".to_string(),
        };
        let app = UniversalApplication;
        app.validate_conversion_spec(&spec).unwrap();
        let plan = app.create_plan(&source, &spec).unwrap();
        assert_eq!(plan.data.ir.nodes.len(), 2);
        assert!(plan
            .data
            .ir
            .nodes
            .iter()
            .all(|node| node.kind == "typescript-dto-lowering"));
        let plan_cache = std::env::temp_dir()
            .join(".universal-cache")
            .join("v1")
            .join(&plan.data.plan_id);

        let result = app
            .convert_typescript_dtos_for_spec(&source, &spec, &output)
            .unwrap();

        assert_eq!(result.data.target, "python-pydantic,rust-struct");
        assert!(output.join("backend/models.py").is_file());
        assert!(output.join("shared/models.rs").is_file());
        assert!(output.join("backend/pyproject.toml").is_file());
        assert!(result.data.files.contains(&"shared/models.rs".to_string()));
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(output.join("universal.manifest.json")).unwrap())
                .unwrap();
        assert_eq!(manifest["status"], "converted");
        assert_eq!(manifest["targets"].as_array().unwrap().len(), 2);
        assert_eq!(
            manifest["source_fingerprint"],
            result.data.source_fingerprint
        );

        fs::remove_dir_all(plan_cache).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reuses_cached_dto_extraction_only_for_unchanged_sources() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        let source_file = source.join("models.ts");
        fs::write(
            &source_file,
            "export interface CachedUser { cache_key: string; }",
        )
        .unwrap();
        let app = UniversalApplication;

        let first = app
            .convert_typescript_dtos(&source, "cache-dto", &root.join("first"), DtoTarget::Rust)
            .unwrap();
        let second = app
            .convert_typescript_dtos(&source, "cache-dto", &root.join("second"), DtoTarget::Rust)
            .unwrap();
        assert_eq!(first.data.parse_cache_status, "miss");
        assert_eq!(second.data.parse_cache_status, "hit");
        assert_eq!(first.data.generation_cache_status, "backend:miss");
        assert_eq!(second.data.generation_cache_status, "backend:hit");

        fs::write(&source_file, "export interface Account { id: string; }").unwrap();
        let changed = app
            .convert_typescript_dtos(&source, "cache-dto", &root.join("changed"), DtoTarget::Rust)
            .unwrap();
        assert_eq!(changed.data.parse_cache_status, "miss");
        assert_eq!(changed.data.generation_cache_status, "backend:miss");
        let generated = fs::read_to_string(root.join("changed/backend/models.rs")).unwrap();
        assert!(generated.contains("pub struct Account"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancellation_before_publish_discards_staged_dto_output() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface CancelCheck { id: string; }",
        )
        .unwrap();
        let destination = root.join("cancelled-output");
        let cancelled = AtomicBool::new(false);
        let spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "cancel-check".to_string(),
            mode: "convert".to_string(),
            targets: std::collections::BTreeMap::from([(
                "backend".to_string(),
                universal_core::TargetSpec {
                    language: "rust".to_string(),
                    framework: None,
                    platform: Some("library".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };

        let result = UniversalApplication.convert_typescript_dtos_for_spec_cancellable(
            &source,
            &spec,
            &destination,
            || cancelled.load(Ordering::Acquire),
            || cancelled.store(true, Ordering::Release),
        );

        assert!(matches!(result, Err(ApplicationError::Cancelled)));
        assert!(!destination.exists());
        assert!(fs::read_dir(&root).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains("universal-dto-staging")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn source_change_before_publish_discards_staged_dto_output() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        let source_file = source.join("models.ts");
        fs::write(
            &source_file,
            "export interface BeforeChange { id: string; }",
        )
        .unwrap();
        let destination = root.join("stale-output");
        let spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "source-change-check".to_string(),
            mode: "convert".to_string(),
            targets: std::collections::BTreeMap::from([(
                "backend".to_string(),
                universal_core::TargetSpec {
                    language: "rust".to_string(),
                    framework: None,
                    platform: Some("library".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };

        let result = UniversalApplication.convert_typescript_dtos_for_spec_cancellable(
            &source,
            &spec,
            &destination,
            || false,
            || {
                fs::write(&source_file, "export interface AfterChange { id: string; }").unwrap();
            },
        );

        assert!(matches!(result, Err(ApplicationError::SourceChanged)));
        assert!(!destination.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn blocks_rust_identifiers_that_cannot_be_emitted() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface User { self: string; }",
        )
        .unwrap();
        let output = root.join("rust-output");
        let error = UniversalApplication
            .convert_typescript_dtos(&source, "dto-app", &output, DtoTarget::Rust)
            .unwrap_err();
        assert!(matches!(error, ApplicationError::Unsupported(_)));
        assert!(!output.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn blocks_duplicate_interface_and_property_names() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface User { id: string; id: number; }",
        )
        .unwrap();
        let app = UniversalApplication;
        let duplicate_property_output = root.join("duplicate-property");
        assert!(matches!(
            app.convert_typescript_dtos(
                &source,
                "dto-app",
                &duplicate_property_output,
                DtoTarget::Rust
            ),
            Err(ApplicationError::Unsupported(_))
        ));
        assert!(!duplicate_property_output.exists());

        fs::write(
            source.join("models.ts"),
            "export interface User { id: string; }",
        )
        .unwrap();
        fs::write(
            source.join("other.ts"),
            "export interface User { name: string; }",
        )
        .unwrap();
        let duplicate_interface_output = root.join("duplicate-interface");
        assert!(matches!(
            app.convert_typescript_dtos(
                &source,
                "dto-app",
                &duplicate_interface_output,
                DtoTarget::Rust
            ),
            Err(ApplicationError::Unsupported(_))
        ));
        assert!(!duplicate_interface_output.exists());
        fs::remove_dir_all(root).unwrap();
    }

    struct PlanFixtureResolver;

    impl ExternalDependencyResolver for PlanFixtureResolver {
        fn id(&self) -> &str {
            "fixture-resolver"
        }

        fn version(&self) -> &str {
            "0.1.0"
        }

        fn resolve(
            &self,
            request: &DependencyResolutionRequest,
        ) -> Result<serde_json::Value, String> {
            let mappings = request
                .dependencies
                .iter()
                .map(|dependency| {
                    serde_json::json!({
                        "source_ecosystem": request.source_ecosystem,
                        "source": dependency.name,
                        "target_ecosystem": request.target_ecosystem,
                        "target": format!("fixture-{}", request.target_ecosystem),
                        "status": "compatible",
                        "rationale": "fixture mapping"
                    })
                })
                .collect::<Vec<_>>();
            Ok(serde_json::json!({
                "protocol_version": 1,
                "plugin": {"id": "fixture-resolver", "version": "0.1.0"},
                "mappings": mappings
            }))
        }
    }

    #[test]
    fn dependency_resolver_participates_in_plan_identity_and_diagnostics() {
        let root = temp_dir();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface User { id: string; }",
        )
        .unwrap();
        fs::write(
            source.join("package.json"),
            r#"{"dependencies":{"express":"^4.18.0"}}"#,
        )
        .unwrap();
        let spec = ArchitectureSpec {
            schema_version: 1,
            project_name: "resolver-plan".to_string(),
            mode: "convert".to_string(),
            targets: BTreeMap::from([(
                "backend".to_string(),
                TargetSpec {
                    language: "python".to_string(),
                    framework: Some("pydantic".to_string()),
                    platform: Some("server".to_string()),
                },
            )]),
            output_strategy: "new-directory".to_string(),
        };
        let app = UniversalApplication;
        let without = app.create_plan(&source, &spec).unwrap();
        let with = app
            .create_plan_with_dependency_resolver(&source, &spec, &PlanFixtureResolver)
            .unwrap();
        assert_ne!(without.data.plan_id, with.data.plan_id);
        let express = with
            .data
            .dependency_mappings
            .iter()
            .find(|mapping| mapping.source == "express")
            .unwrap();
        assert_eq!(express.target.as_deref(), Some("fixture-pip"));
        assert_eq!(express.provenance, "fixture-resolver@0.1.0");
        assert!(with
            .data
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "dependency-mapping-conflict"));

        let repeated = app
            .create_plan_with_dependency_resolver(&source, &spec, &PlanFixtureResolver)
            .unwrap();
        assert_eq!(with.data.plan_id, repeated.data.plan_id);
        assert_eq!(
            with.data.dependency_mappings,
            repeated.data.dependency_mappings
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cache_keys_separate_every_declared_dimension() {
        let base = cache_key(
            "dto-generation",
            &[
                ("source", "source-digest"),
                ("dependency", "dependency-digest"),
                ("target", "rust-struct"),
                ("plugin", "plugin-digest"),
                ("config", "release"),
            ],
        );
        assert_eq!(
            base,
            cache_key(
                "dto-generation",
                &[
                    ("source", "source-digest"),
                    ("dependency", "dependency-digest"),
                    ("target", "rust-struct"),
                    ("plugin", "plugin-digest"),
                    ("config", "release"),
                ],
            )
        );
        for (index, replacement) in [
            ("source", "changed-source"),
            ("dependency", "changed-dependency"),
            ("target", "python-pydantic"),
            ("plugin", "changed-plugin"),
            ("config", "debug"),
        ] {
            let mut parts = vec![
                ("source", "source-digest"),
                ("dependency", "dependency-digest"),
                ("target", "rust-struct"),
                ("plugin", "plugin-digest"),
                ("config", "release"),
            ];
            let position = parts.iter().position(|(name, _)| *name == index).unwrap();
            parts[position].1 = replacement;
            assert_ne!(base, cache_key("dto-generation", &parts), "{index}");
        }
        assert_ne!(base, cache_key("dto-extraction", &[]));
    }

    #[test]
    fn cache_integrity_discards_tampered_entries() {
        let root = temp_dir();
        let source = root.join(format!("cache-integrity-{}", std::process::id()));
        fs::create_dir_all(&source).unwrap();
        fs::write(
            source.join("models.ts"),
            "export interface IntegrityModel { id: string; }",
        )
        .unwrap();
        let app = UniversalApplication;
        let first = app
            .convert_typescript_dtos(
                &source,
                "cache-integrity",
                &root.join("first"),
                DtoTarget::Rust,
            )
            .unwrap();
        assert_eq!(first.data.parse_cache_status, "miss");
        let second = app
            .convert_typescript_dtos(
                &source,
                "cache-integrity",
                &root.join("second"),
                DtoTarget::Rust,
            )
            .unwrap();
        assert_eq!(second.data.parse_cache_status, "hit");

        let source_fingerprint = file_fingerprint(&source).unwrap();
        let frontend_fingerprint =
            fingerprint_plugin_manifests(&[TypeScriptDtoFrontend::default().manifest]).unwrap();
        let key = cache_key(
            "typescript-dto-extraction",
            &[
                ("source", &source_fingerprint),
                ("frontend", &frontend_fingerprint),
            ],
        );
        assert!(tamper_dto_extraction_entry(&key));

        let third = app
            .convert_typescript_dtos(
                &source,
                "cache-integrity",
                &root.join("third"),
                DtoTarget::Rust,
            )
            .unwrap();
        assert_eq!(third.data.parse_cache_status, "miss");
        assert_eq!(
            third.data.generation_cache_status,
            second.data.generation_cache_status
        );
        assert_eq!(third.data.dtos, second.data.dtos);
        assert_eq!(third.data.files, second.data.files);
        let model = second
            .data
            .files
            .iter()
            .find(|file| file.ends_with("models.rs"))
            .expect("a generated Rust model file");
        assert_eq!(
            fs::read(root.join("second").join(model)).unwrap(),
            fs::read(root.join("third").join(model)).unwrap(),
            "a cache miss must produce identical content"
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cache_snapshots_report_bounds_and_counters() {
        let _ = DTO_EXTRACTION_CACHE.get_or_init(|| Mutex::new(VecDeque::new()));
        let _ = DTO_GENERATION_CACHE.get_or_init(|| Mutex::new(VecDeque::new()));
        let snapshots = cache_snapshots();
        assert_eq!(snapshots.len(), 8);
        let extraction = snapshots
            .iter()
            .find(|snapshot| snapshot.name == "typescript-dto-extraction")
            .unwrap();
        assert_eq!(extraction.max_entries, MAX_DTO_CACHE_ENTRIES);
        assert_eq!(extraction.max_bytes, MAX_DTO_CACHE_BYTES);
        assert!(!extraction.persistent);
        let module_ir = snapshots
            .iter()
            .find(|snapshot| snapshot.name == "module-ir")
            .unwrap();
        assert_eq!(module_ir.max_entries, 32);
        assert_eq!(module_ir.max_bytes, 32 * 1024 * 1024);
        assert!(!module_ir.persistent);
        let module_output = snapshots
            .iter()
            .find(|snapshot| snapshot.name == "module-output")
            .unwrap();
        assert_eq!(module_output.max_entries, 16);
        assert_eq!(module_output.max_bytes, 16 * 1024 * 1024);
        assert!(!module_output.persistent);
        let module_output_disk = snapshots
            .iter()
            .find(|snapshot| snapshot.name == "module-output-disk")
            .unwrap();
        assert_eq!(module_output_disk.max_entries, 64);
        assert_eq!(module_output_disk.max_bytes, 64 * 1024 * 1024);
        assert!(module_output_disk.persistent);
        let module_files = snapshots
            .iter()
            .find(|snapshot| snapshot.name == "module-files")
            .unwrap();
        assert!(!module_files.persistent);
        assert!(module_files.max_entries > 0);
        let module_files_disk = snapshots
            .iter()
            .find(|snapshot| snapshot.name == "module-files-disk")
            .unwrap();
        assert!(module_files_disk.persistent);
        let plan = snapshots
            .iter()
            .find(|snapshot| snapshot.name == "plan")
            .unwrap();
        assert!(plan.persistent);
        assert_eq!(plan.max_entries, MAX_PLAN_CACHE_ENTRIES);
    }

    #[test]
    fn plan_cache_bounds_evict_the_oldest_entries() {
        let root = temp_dir();
        let entries_root = root.join("v1");
        for index in 0..5u64 {
            let entry = entries_root.join(format!("plan-{index}"));
            fs::create_dir_all(&entry).unwrap();
            let plan_file = entry.join("plan.json");
            fs::write(&plan_file, vec![b'x'; 100]).unwrap();
            let file = fs::OpenOptions::new().write(true).open(&plan_file).unwrap();
            file.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(1_000 + index))
                .unwrap();
        }

        let removed = enforce_plan_cache_bounds(&entries_root, 3, u64::MAX);
        assert_eq!(removed, 2);
        let remaining = scan_plan_cache_entries(&entries_root)
            .into_iter()
            .map(|(path, _, _)| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(remaining, vec!["plan-2", "plan-3", "plan-4"]);

        let removed = enforce_plan_cache_bounds(&entries_root, 10, 150);
        assert!(removed >= 1);
        assert!(
            scan_plan_cache_entries(&entries_root)
                .iter()
                .map(|entry| entry.1)
                .sum::<u64>()
                <= 150
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn plan_cache_schema_migrates_and_invalidates_older_entries() {
        let root = temp_dir();
        assert_eq!(migrate_plan_cache_schema(&root), "initialized");
        assert_eq!(plan_cache_schema_status(&root), "current");

        let entry = root.join("v1").join("plan-old");
        fs::create_dir_all(&entry).unwrap();
        fs::write(entry.join("plan.json"), "{}").unwrap();
        fs::write(
            plan_cache_schema_path(&root),
            serde_json::json!({"schema_version": 0}).to_string(),
        )
        .unwrap();
        assert_eq!(migrate_plan_cache_schema(&root), "migrated");
        assert!(!entry.exists());
        assert_eq!(plan_cache_schema_status(&root), "current");

        fs::write(
            plan_cache_schema_path(&root),
            serde_json::json!({"schema_version": 99}).to_string(),
        )
        .unwrap();
        assert_eq!(migrate_plan_cache_schema(&root), "future");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn plan_cache_inspection_and_clear_are_bounded() {
        let root = temp_dir();
        let entries_root = root.join("v1");
        for index in 0..3u64 {
            let entry = entries_root.join(format!("inspect-{index}"));
            fs::create_dir_all(&entry).unwrap();
            fs::write(entry.join("plan.json"), "{}").unwrap();
        }
        let snapshot = plan_cache_snapshot_at(&root);
        assert_eq!(snapshot.entries, 3);
        assert_eq!(snapshot.bytes, 6);
        assert_eq!(snapshot.max_entries, MAX_PLAN_CACHE_ENTRIES);
        assert_eq!(snapshot.max_bytes, MAX_PLAN_CACHE_BYTES);

        assert_eq!(clear_plan_cache_at(&root).unwrap(), 3);
        assert_eq!(plan_cache_snapshot_at(&root).entries, 0);
        assert_eq!(clear_plan_cache_at(&root).unwrap(), 0);
    }

    #[test]
    fn shared_cache_directory_must_be_private_and_unlinked() {
        let root = temp_dir();
        let cache = root.join("cache");

        // Absent: created and accepted. Existing: reused, so separate
        // processes share entries.
        assert!(prepare_private_cache_directory(&cache));
        assert!(cache.is_dir());
        assert!(prepare_private_cache_directory(&cache));

        // A non-directory is refused instead of being replaced.
        let file = root.join("file-cache");
        fs::write(&file, b"not a directory").unwrap();
        assert!(!prepare_private_cache_directory(&file));
        assert_eq!(fs::read(&file).unwrap(), b"not a directory");

        // A link is refused even when its target is a valid private directory.
        let link = root.join("linked-cache");
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&cache, &link).is_ok();
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_dir(&cache, &link).is_ok();
        if created {
            assert!(!prepare_private_cache_directory(&link));
        }

        // Group/other access is tightened when the directory is ours.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&cache, fs::Permissions::from_mode(0o777)).unwrap();
            assert!(prepare_private_cache_directory(&cache));
            assert_eq!(
                fs::metadata(&cache).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cache_metadata_writes_never_follow_a_planted_link() {
        let root = temp_dir();
        let cache = root.join("cache");
        fs::create_dir(&cache).unwrap();
        let victim = root.join("victim.txt");
        fs::write(&victim, b"precious").unwrap();
        let metadata = cache.join("schema.json");
        #[cfg(unix)]
        let planted = std::os::unix::fs::symlink(&victim, &metadata).is_ok();
        #[cfg(windows)]
        let planted = std::os::windows::fs::symlink_file(&victim, &metadata).is_ok();
        if planted {
            write_cache_file_atomically(&metadata, b"{\"schema_version\":1}").unwrap();
            // The link was replaced; its target was never written through.
            assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
            assert_eq!(
                fs::read_to_string(&metadata).unwrap(),
                "{\"schema_version\":1}"
            );
            assert!(!fs::symlink_metadata(&metadata)
                .unwrap()
                .file_type()
                .is_symlink());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
