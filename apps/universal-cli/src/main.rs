#![recursion_limit = "256"]

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams, CreateTaskResult,
    DetailedTask, ErrorData, GetPromptRequestParams, GetPromptResponse, GetPromptResult,
    GetTaskParams, GetTaskResult, Implementation, InputRequiredResult, ListPromptsResult,
    ListResourceTemplatesResult, ListResourcesResult, ListToolsResult, ProgressNotificationParam,
    ProgressToken, ProtocolVersion, ReadResourceRequestParams, ReadResourceResponse,
    ReadResourceResult, ServerCapabilities, ServerConfig, Task, TaskPayload, TaskStatus,
    UpdateTaskParams,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::task_manager::{TaskContext, TaskExit, TaskFuture, TaskManager, TaskOptions};
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::{service::ServiceExt, RoleServer, ServerHandler};
use serde::de::DeserializeOwned;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use universal_application::UniversalApplication;
use universal_config::{
    example_spec, example_spec_for_targets, parse_spec, read_spec, validate_and_parse,
    ScaffoldTargets,
};
use universal_project::{
    canonicalize_root, compare_project_files, file_fingerprint, ProjectFileChanges,
};

const EXIT_INVALID_ARGUMENT: i32 = 2;
const EXIT_UNSUPPORTED: i32 = 3;
const EXIT_FAILED_PREFLIGHT: i32 = 4;
const EXIT_TOOLCHAIN_MISSING: i32 = 5;
const EXIT_VALIDATION_FAILURE: i32 = 6;
const EXIT_OUTPUT_CONFLICT: i32 = 7;
const EXIT_INTERNAL_ERROR: i32 = 10;
const MAX_TOOLCHAIN_IDENTITY_BYTES: u64 = 256 * 1024 * 1024;
const MAX_TOOLCHAIN_PROBES_IN_FLIGHT: usize = 4;
const MAX_TOOL_OUTPUT_BYTES: usize = 256 * 1024;
const MAX_TOOL_DIAGNOSTICS: usize = 256;
const TOOL_PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const TOOL_EXECUTION_TIMEOUT: Duration = Duration::from_secs(300);
const VALIDATE_CONFIRMATION: &str = "UNIVERSAL-VALIDATE-CONFIRMED";
const CACHE_CLEAR_CONFIRMATION: &str = "UNIVERSAL-CACHE-CLEAR-CONFIRMED";
const PYTHON_AST_VALIDATION: &str = r#"import ast, pathlib, sys
root = pathlib.Path(sys.argv[1])
if root.is_symlink():
    raise SystemExit('Python validation root must not be a symlink')
for path in root.rglob('*.py'):
    if not path.is_symlink():
        ast.parse(path.read_text(encoding='utf-8'), filename=str(path))"#;
const MCP_PROTOCOL_VERSION: &str = "2025-11-25";
const MAX_MCP_JOBS: usize = 64;
const MAX_ACTIVE_MCP_JOBS: usize = 2;
const MAX_MCP_PLAN_BYTES: u64 = 1024 * 1024;
const MCP_TASK_TTL_MS: u64 = 30 * 60 * 1000;
const MCP_TASK_POLL_INTERVAL_MS: u64 = 1000;
static MCP_JOB_COUNTER: AtomicU64 = AtomicU64::new(1);
static APPROVAL_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Explicit source language for module conversion. The values match the
/// built-in semantic frontends; JavaScript is parsed by the TypeScript
/// frontend after JSDoc normalization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SourceLanguageSelection {
    TypeScript,
    JavaScript,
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

impl SourceLanguageSelection {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "typescript" => Ok(Self::TypeScript),
            "javascript" => Ok(Self::JavaScript),
            "python" => Ok(Self::Python),
            "go" => Ok(Self::Go),
            "java" => Ok(Self::Java),
            "rust" => Ok(Self::Rust),
            "c" => Ok(Self::C),
            "cpp" => Ok(Self::Cpp),
            "csharp" => Ok(Self::CSharp),
            "kotlin" => Ok(Self::Kotlin),
            "dart" => Ok(Self::Dart),
            "swift" => Ok(Self::Swift),
            "scala" => Ok(Self::Scala),
            "zig" => Ok(Self::Zig),
            "php" => Ok(Self::Php),
            "vbnet" => Ok(Self::VBNet),
            "objective-c" => Ok(Self::ObjectiveC),
            other => Err(format!(
                "unsupported source language `{other}`; expected one of typescript, javascript, python, go, java, rust, c, cpp, csharp, kotlin, dart, swift, scala, zig, php, vbnet, objective-c"
            )),
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::TypeScript => "typescript",
            Self::JavaScript => "javascript",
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

    /// Extensions the matching built-in semantic frontend can parse.
    fn matches_path(self, path: &str) -> bool {
        let extension = Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or_default();
        match self {
            Self::TypeScript => matches!(extension, "ts" | "tsx"),
            Self::JavaScript => matches!(extension, "js" | "mjs"),
            Self::Python => extension == "py",
            Self::Go => extension == "go" && !path.ends_with("_test.go"),
            Self::Java => extension == "java",
            Self::Rust => extension == "rs",
            Self::C => extension == "c",
            Self::Cpp => matches!(extension, "cpp" | "cc" | "cxx"),
            Self::CSharp => extension == "cs",
            Self::Kotlin => matches!(extension, "kt" | "kts"),
            Self::Dart => extension == "dart",
            Self::Swift => extension == "swift",
            Self::Scala => matches!(extension, "scala" | "sc"),
            Self::Zig => extension == "zig",
            Self::Php => extension == "php",
            Self::VBNet => extension == "vb",
            Self::ObjectiveC => matches!(extension, "m" | "mm"),
        }
    }
}

#[allow(dead_code)]
fn source_language_for_component(name: &str) -> Option<SourceLanguageSelection> {
    match name {
        "TypeScript" => Some(SourceLanguageSelection::TypeScript),
        "JavaScript" => Some(SourceLanguageSelection::JavaScript),
        "Python" => Some(SourceLanguageSelection::Python),
        "Go" => Some(SourceLanguageSelection::Go),
        "Java" | "Java/Kotlin" => Some(SourceLanguageSelection::Java),
        "Rust" => Some(SourceLanguageSelection::Rust),
        "C" => Some(SourceLanguageSelection::C),
        "C++" => Some(SourceLanguageSelection::Cpp),
        "C#" => Some(SourceLanguageSelection::CSharp),
        "Kotlin" => Some(SourceLanguageSelection::Kotlin),
        "Dart" => Some(SourceLanguageSelection::Dart),
        "Swift" => Some(SourceLanguageSelection::Swift),
        "Scala" => Some(SourceLanguageSelection::Scala),
        "Zig" => Some(SourceLanguageSelection::Zig),
        "PHP" => Some(SourceLanguageSelection::Php),
        "VB.NET" => Some(SourceLanguageSelection::VBNet),
        "Objective-C" => Some(SourceLanguageSelection::ObjectiveC),
        _ => None,
    }
}

struct ConvertOptions {
    path: Option<PathBuf>,
    spec: Option<PathBuf>,
    output: Option<PathBuf>,
    json: bool,
    frontend_plugin: Option<String>,
    dependency_plugin: Option<String>,
    validator_plugin: Option<String>,
    source_language: Option<SourceLanguageSelection>,
    /// Repeatable `--target` fan-out shorthand (used without `--spec`).
    targets: Vec<String>,
    /// `--source` selection shorthand: `all-supported`, `all`, or comma-separated languages.
    source: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct CompatibilityArgs {
    source: Option<String>,
    target: Option<String>,
    inventory: Option<PathBuf>,
    sources: Option<String>,
    targets: Vec<String>,
    json: bool,
}

enum Commands {
    Init(Option<PathBuf>, bool, bool),
    Analyze(Option<PathBuf>, bool),
    Projects(Option<PathBuf>, bool),
    Parse(Option<PathBuf>, bool),
    Languages,
    Targets,
    Frameworks,
    Plugins,
    PluginInfo(String),
    PluginInstall(PathBuf, bool, Option<String>),
    PluginRemove(String, bool, Option<String>),
    PluginRollback(String, bool, Option<String>),
    PluginConformance(String),
    Compare(PathBuf, PathBuf, bool),
    Inventory(Option<PathBuf>, bool),
    Compatibility(CompatibilityArgs),
    SpecValidate(PathBuf, bool),
    Plan(
        Option<PathBuf>,
        Option<PathBuf>,
        Option<PathBuf>,
        bool,
        Option<String>,
    ),
    Preview(
        Option<PathBuf>,
        Option<PathBuf>,
        Option<PathBuf>,
        bool,
        Option<String>,
    ),
    Convert(ConvertOptions),
    Watch(Option<PathBuf>, Option<PathBuf>, bool, bool),
    Validate(PathBuf, bool, bool, bool, Option<String>),
    Replace(PathBuf, PathBuf, bool, Option<String>),
    Backups(Option<PathBuf>),
    Recover(Option<PathBuf>, bool, bool, Option<String>),
    History(Option<PathBuf>),
    Report(Option<PathBuf>, bool),
    JobsList(bool),
    JobsStatus(String, bool),
    JobsResult(String, bool),
    JobsCancel(String, bool),
    Approve(String, Option<String>, bool),
    Restore(PathBuf, PathBuf, bool, Option<String>),
    Doctor(bool),
    ToolchainsList,
    ToolchainsDoctor,
    ToolchainsInstall(String, bool),
    CacheStats(bool),
    CacheInspect(bool),
    CacheClear(bool, Option<String>),
    Mcp {
        stdio: bool,
        doctor: bool,
        json: bool,
        allow_new_output: bool,
    },
    Sbom,
    Version,
    LicenseReport,
}

struct ParsedOptions {
    positionals: Vec<String>,
    values: BTreeMap<String, String>,
    json: bool,
    stdio: bool,
    mcp_doctor: bool,
    allow_mcp_new_output: bool,
    allow_destructive: bool,
    confirmation: Option<String>,
    allow_execution: bool,
    run_validation: bool,
    once: bool,
    editor: bool,
}

fn print_help() {
    println!(
        "UNIVERSAL - Deterministic terminal-first project compiler\n\n\
         Usage: universal [COMMAND]\n\n\
         Commands:\n\
           init [path] [--editor]         Create a structured project spec, optionally editing it\n\
           analyze [path] [--json]        Analyze local project evidence\n\
           inventory [path] [--json]      Multi-language source inventory (components, groups, files)\n\
           projects [path] [--json]       List manifest-backed project candidates\n\
           parse [path] [--json]          Syntax-only TypeScript/TSX parse report\n\
           languages | targets | frameworks\n\
           plugins [info <plugin-id>]\n\
           plugins install <bundle-path> [--allow-destructive --confirm UNIVERSAL-PLUGIN-REPLACE-CONFIRMED]\n\
           plugins remove <plugin-id> --allow-destructive --confirm UNIVERSAL-PLUGIN-REMOVE-CONFIRMED\n\
           plugins rollback <plugin-id> --allow-destructive --confirm UNIVERSAL-PLUGIN-ROLLBACK-CONFIRMED\n\
           plugins conformance <plugin-id>\n\
           compare <path-a> <path-b> [--json]\n\
           compatibility <source> <target>\n\
           compatibility --inventory <path> --targets <python,rust,go> [--sources all|typescript,python,...] [--json]\n\
           spec validate <file> [--json]\n\
           plan [path] --spec <file> [--output <path>] [--dependency-plugin <id>] [--json]\n\
           preview [path] --spec <file> [--output <path>] [--dependency-plugin <id>] [--json]\n\
           watch [path] --spec <file> [--once] [--json]\n\
           convert [path] --spec <file> [--output <path>] [--source-language <typescript|javascript|python|go|java|rust|c|cpp|csharp|kotlin|dart|swift|scala|zig|php|vbnet|objective-c>] [--frontend-plugin <id>] [--dependency-plugin <id>] [--validator-plugin <id>] [--json]\n\
           convert [path] --target <python|rust|go> [--target ...] [--source all-supported] [--output <path>] [--json]\n\
           validate <output-path> [--json]\n\
           validate <output-path> --run --allow-execution --confirm UNIVERSAL-VALIDATE-CONFIRMED\n\
           replace <output-path> --spec <file> --allow-destructive --confirm <text>\n\
           backups [directory]\n\
           recover [directory] [--run --confirm UNIVERSAL-RECOVER-CONFIRMED] [--json]\n\
           history [directory]            List persisted UNIVERSAL reports under a directory\n\
           report [path] [--json]          Read one bounded output report bundle\n\
           jobs list [--json]             List persisted MCP jobs for this workspace\n\
           jobs status <job-id> [--json]  Get MCP job status\n\
           jobs result <job-id> [--json]  Read the persisted final result or terminal error\n\
           jobs cancel <job-id> [--json]  Request safe MCP job cancellation\n\
           approve <challenge-id> [--json]  Confirm a pending request in the local interactive terminal\n\
           restore <backup-path> --destination <path> --allow-destructive --confirm <text>\n\
           doctor [--json]\n\
           toolchains list | toolchains doctor\n\
           toolchains install <toolchain-id> [--json]  Fail closed; no trusted installer source is configured\n\
           cache stats | cache inspect [--json]\n\
           cache clear --confirm UNIVERSAL-CACHE-CLEAR-CONFIRMED [--json]\n\
           mcp --stdio\n\
           mcp --stdio --allow-new-output  Enable explicitly requested safe new-directory conversion jobs\n\
           mcp --doctor [--json]\n\
           sbom                            Emit a CycloneDX SBOM for the locked workspace dependency graph\n\
           version | license-report\n\n\
         Running without a command starts the interactive terminal wizard."
    );
}

fn parse_options(args: &[String]) -> Result<ParsedOptions, String> {
    let mut positional = Vec::new();
    let mut values = BTreeMap::new();
    let mut json = false;
    let mut stdio = false;
    let mut mcp_doctor = false;
    let mut allow_mcp_new_output = false;
    let mut allow_destructive = false;
    let mut confirmation = None;
    let mut allow_execution = false;
    let mut run_validation = false;
    let mut once = false;
    let mut editor = false;
    let mut index = 0;
    while index < args.len() {
        let current = &args[index];
        match current.as_str() {
            "--json" => json = true,
            "--stdio" => stdio = true,
            "--doctor" => mcp_doctor = true,
            "--allow-new-output" => allow_mcp_new_output = true,
            "--allow-execution" => allow_execution = true,
            "--run" => run_validation = true,
            "--once" => once = true,
            "--editor" => editor = true,
            "--allow-destructive" => allow_destructive = true,
            "--spec"
            | "--output"
            | "--confirm"
            | "--destination"
            | "--inventory"
            | "--sources"
            | "--source-language"
            | "--frontend-plugin"
            | "--dependency-plugin"
            | "--validator-plugin" => {
                if values.contains_key(current) {
                    return Err(format!("option {current} was provided more than once"));
                }
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| format!("{current} requires a value"))?;
                if value.starts_with("--") {
                    return Err(format!("{current} requires a value"));
                }
                if current == "--confirm" {
                    if confirmation.is_some() {
                        return Err("option --confirm was provided more than once".to_string());
                    }
                    confirmation = Some(value.clone());
                }
                values.insert(current.clone(), value.clone());
            }
            "--target" | "--targets" => {
                // Repeatable and comma-separated; stored comma-joined.
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--target requires a value".to_string())?;
                if value.starts_with("--") {
                    return Err("--target requires a value".to_string());
                }
                match values.get_mut("--target") {
                    Some(existing) => {
                        existing.push(',');
                        existing.push_str(value);
                    }
                    None => {
                        values.insert("--target".to_string(), value.clone());
                    }
                }
            }
            option if option.starts_with('-') => {
                return Err(format!("unknown option: {option}"));
            }
            _ => positional.push(current.clone()),
        }
        index += 1;
    }
    Ok(ParsedOptions {
        positionals: positional,
        values,
        json,
        stdio,
        mcp_doctor,
        allow_mcp_new_output,
        allow_destructive,
        confirmation: confirmation.take(),
        allow_execution,
        run_validation,
        once,
        editor,
    })
}

fn one_or_zero_positionals(values: &[String], name: &str) -> Result<Option<PathBuf>, String> {
    if values.len() > 1 {
        return Err(format!("{name} accepts at most one path"));
    }
    Ok(values.first().map(PathBuf::from))
}

fn parse_cli() -> Result<Option<Commands>, String> {
    let mut raw = std::env::args().skip(1).collect::<Vec<_>>();
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.iter().any(|arg| arg == "--help" || arg == "-h") {
        print_help();
        std::process::exit(0);
    }
    if raw.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("universal {}", env!("CARGO_PKG_VERSION"));
        std::process::exit(0);
    }
    let command = raw.remove(0);
    let parsed = parse_options(&raw)?;
    let positionals = parsed.positionals;
    let options = parsed.values;
    let json = parsed.json;
    let stdio = parsed.stdio;
    let mcp_doctor = parsed.mcp_doctor;
    let allow_mcp_new_output = parsed.allow_mcp_new_output;
    let allow_destructive = parsed.allow_destructive;
    let confirmation = parsed.confirmation;
    let allow_execution = parsed.allow_execution;
    let run_validation = parsed.run_validation;
    let once = parsed.once;
    let editor = parsed.editor;
    let option_path = |key: &str| options.get(key).map(PathBuf::from);
    let command = match command.as_str() {
        "init" => Commands::Init(one_or_zero_positionals(&positionals, "init")?, json, editor),
        "analyze" => Commands::Analyze(one_or_zero_positionals(&positionals, "analyze")?, json),
        "inventory" => {
            Commands::Inventory(one_or_zero_positionals(&positionals, "inventory")?, json)
        }
        "projects" => Commands::Projects(one_or_zero_positionals(&positionals, "projects")?, json),
        "parse" => Commands::Parse(one_or_zero_positionals(&positionals, "parse")?, json),
        "languages" if positionals.is_empty() => Commands::Languages,
        "targets" if positionals.is_empty() => Commands::Targets,
        "frameworks" if positionals.is_empty() => Commands::Frameworks,
        "plugins" if positionals.is_empty() => Commands::Plugins,
        "plugins" if positionals.len() == 2 && positionals[0] == "info" => {
            Commands::PluginInfo(positionals[1].clone())
        }
        "plugins" if positionals.len() == 2 && positionals[0] == "install" => {
            Commands::PluginInstall(
                PathBuf::from(&positionals[1]),
                allow_destructive,
                confirmation.clone(),
            )
        }
        "plugins" if positionals.len() == 2 && positionals[0] == "remove" => {
            Commands::PluginRemove(
                positionals[1].clone(),
                allow_destructive,
                confirmation.clone(),
            )
        }
        "plugins" if positionals.len() == 2 && positionals[0] == "rollback" => {
            Commands::PluginRollback(
                positionals[1].clone(),
                allow_destructive,
                confirmation.clone(),
            )
        }
        "plugins" if positionals.len() == 2 && positionals[0] == "conformance" => {
            Commands::PluginConformance(positionals[1].clone())
        }
        "compare" if positionals.len() == 2 => Commands::Compare(
            PathBuf::from(&positionals[0]),
            PathBuf::from(&positionals[1]),
            json,
        ),
        "compatibility" if positionals.len() == 2 => Commands::Compatibility(CompatibilityArgs {
            source: Some(positionals[0].clone()),
            target: Some(positionals[1].clone()),
            inventory: option_path("--inventory"),
            sources: options.get("--sources").cloned(),
            targets: split_csv(options.get("--target").map(String::as_str)),
            json,
        }),
        "compatibility" if option_path("--inventory").is_some() => {
            Commands::Compatibility(CompatibilityArgs {
                source: None,
                target: None,
                inventory: option_path("--inventory"),
                sources: options.get("--sources").cloned(),
                targets: split_csv(options.get("--target").map(String::as_str)),
                json,
            })
        }
        "spec" if positionals.first().is_some_and(|value| value == "validate") => {
            if positionals.len() != 2 {
                return Err("usage: universal spec validate <file> [--json]".to_string());
            }
            Commands::SpecValidate(PathBuf::from(&positionals[1]), json)
        }
        "plan" => {
            let path = one_or_zero_positionals(&positionals, "plan")?;
            Commands::Plan(
                path,
                option_path("--spec"),
                option_path("--output"),
                json,
                options.get("--dependency-plugin").cloned(),
            )
        }
        "preview" => {
            let path = one_or_zero_positionals(&positionals, "preview")?;
            Commands::Preview(
                path,
                option_path("--spec"),
                option_path("--output"),
                json,
                options.get("--dependency-plugin").cloned(),
            )
        }
        "convert" => {
            let path = one_or_zero_positionals(&positionals, "convert")?;
            let source_language = options
                .get("--source-language")
                .map(|value| SourceLanguageSelection::parse(value))
                .transpose()?;
            Commands::Convert(ConvertOptions {
                path,
                spec: option_path("--spec"),
                output: option_path("--output"),
                json,
                frontend_plugin: options.get("--frontend-plugin").cloned(),
                dependency_plugin: options.get("--dependency-plugin").cloned(),
                validator_plugin: options.get("--validator-plugin").cloned(),
                source_language,
                targets: split_csv(options.get("--target").map(String::as_str)),
                source: options.get("--sources").cloned(),
            })
        }
        "watch" => {
            let path = one_or_zero_positionals(&positionals, "watch")?;
            Commands::Watch(path, option_path("--spec"), json, once)
        }
        "validate" if positionals.len() == 1 => Commands::Validate(
            PathBuf::from(&positionals[0]),
            json,
            allow_execution,
            run_validation,
            confirmation.clone(),
        ),
        "replace" if positionals.len() == 1 => Commands::Replace(
            PathBuf::from(&positionals[0]),
            option_path("--spec").ok_or_else(|| "--spec is required".to_string())?,
            allow_destructive,
            confirmation.clone(),
        ),
        "backups" if positionals.len() <= 1 => {
            Commands::Backups(one_or_zero_positionals(&positionals, "backups")?)
        }
        "recover" if positionals.len() <= 1 => Commands::Recover(
            one_or_zero_positionals(&positionals, "recover")?,
            json,
            run_validation,
            confirmation.clone(),
        ),
        "history" if positionals.len() <= 1 => {
            Commands::History(one_or_zero_positionals(&positionals, "history")?)
        }
        "report" if positionals.len() <= 1 => {
            Commands::Report(one_or_zero_positionals(&positionals, "report")?, json)
        }
        "jobs" if positionals.as_slice() == ["list"] => Commands::JobsList(json),
        "jobs" if positionals.len() == 2 && positionals[0] == "status" => {
            Commands::JobsStatus(positionals[1].clone(), json)
        }
        "jobs" if positionals.len() == 2 && positionals[0] == "result" => {
            Commands::JobsResult(positionals[1].clone(), json)
        }
        "jobs" if positionals.len() == 2 && positionals[0] == "cancel" => {
            Commands::JobsCancel(positionals[1].clone(), json)
        }
        "approve" if positionals.len() == 1 => {
            Commands::Approve(positionals[0].clone(), confirmation.clone(), json)
        }
        "restore" if positionals.len() == 1 => Commands::Restore(
            PathBuf::from(&positionals[0]),
            option_path("--destination").ok_or_else(|| "--destination is required".to_string())?,
            allow_destructive,
            confirmation.clone(),
        ),
        "doctor" if positionals.is_empty() => Commands::Doctor(json),
        "toolchains" if positionals.as_slice() == ["list"] => Commands::ToolchainsList,
        "toolchains" if positionals.as_slice() == ["doctor"] => Commands::ToolchainsDoctor,
        "toolchains" if positionals.len() == 2 && positionals[0] == "install" => {
            Commands::ToolchainsInstall(positionals[1].clone(), json)
        }
        "cache" if positionals.as_slice() == ["stats"] => Commands::CacheStats(json),
        "cache" if positionals.as_slice() == ["inspect"] => Commands::CacheInspect(json),
        "cache" if positionals.as_slice() == ["clear"] => {
            Commands::CacheClear(json, confirmation.clone())
        }
        "mcp" if positionals.is_empty() => Commands::Mcp {
            stdio,
            doctor: mcp_doctor,
            json,
            allow_new_output: allow_mcp_new_output,
        },
        "sbom" if positionals.is_empty() => Commands::Sbom,
        "version" if positionals.is_empty() => Commands::Version,
        "license-report" if positionals.is_empty() => Commands::LicenseReport,
        _ => return Err(format!("invalid command or arguments: {command}")),
    };
    if matches!(command, Commands::History(_))
        && (!options.is_empty()
            || stdio
            || mcp_doctor
            || allow_destructive
            || confirmation.is_some()
            || allow_execution
            || run_validation
            || editor)
    {
        return Err("history accepts only an optional directory path and --json".to_string());
    }
    if command_name_requires_json_only(&command) && !options.is_empty() {
        // The matrix form of `compatibility` legitimately carries
        // --inventory/--sources/--target; every other option stays invalid.
        let matrix_options = matches!(command, Commands::Compatibility(..))
            && options
                .keys()
                .all(|key| matches!(key.as_str(), "--inventory" | "--sources" | "--target"));
        if !matrix_options {
            return Err("options --spec and --output are not valid for this command".to_string());
        }
    }
    if matches!(command, Commands::CacheClear(..)) {
        if let Some(option) = options.keys().find(|key| key.as_str() != "--confirm") {
            return Err(format!("{option} is not valid for `cache clear`"));
        }
    }
    if confirmation.is_some()
        && !matches!(
            command,
            Commands::Approve(..)
                | Commands::Validate(..)
                | Commands::Recover(..)
                | Commands::Replace(..)
                | Commands::Restore(..)
                | Commands::CacheClear(..)
                | Commands::PluginInstall(..)
                | Commands::PluginRemove(..)
                | Commands::PluginRollback(..)
        )
    {
        return Err("--confirm is not valid for this command".to_string());
    }
    if !matches!(command, Commands::Mcp { .. }) && stdio {
        return Err("--stdio is valid only for `mcp`".to_string());
    }
    if once && !matches!(command, Commands::Watch(..)) {
        return Err("--once is valid only for `watch`".to_string());
    }
    if editor && !matches!(command, Commands::Init(..)) {
        return Err("--editor is valid only for `init`".to_string());
    }
    if !matches!(command, Commands::Convert(..)) {
        if let Some(option) = [
            "--frontend-plugin",
            "--validator-plugin",
            "--source-language",
        ]
        .iter()
        .find(|option| options.contains_key(**option))
        {
            return Err(format!("{option} is valid only for `convert`"));
        }
    }
    if !matches!(
        command,
        Commands::Plan(..) | Commands::Preview(..) | Commands::Convert(..)
    ) && options.contains_key("--dependency-plugin")
    {
        return Err(
            "--dependency-plugin is valid only for `plan`, `preview` and `convert`".to_string(),
        );
    }
    if !matches!(command, Commands::Restore(..)) && options.contains_key("--destination") {
        return Err("--destination is valid only for `restore`".to_string());
    }
    if !matches!(command, Commands::Convert(..) | Commands::Compatibility(..))
        && options.contains_key("--target")
    {
        return Err("--target is valid only for `convert` and `compatibility`".to_string());
    }
    if !matches!(command, Commands::Convert(..) | Commands::Compatibility(..))
        && options.contains_key("--sources")
    {
        return Err("--sources is valid only for `convert` and `compatibility`".to_string());
    }
    if !matches!(command, Commands::Compatibility(..)) && options.contains_key("--inventory") {
        return Err("--inventory is valid only for `compatibility`".to_string());
    }
    if allow_destructive
        && !matches!(
            command,
            Commands::PluginInstall(..)
                | Commands::PluginRemove(..)
                | Commands::PluginRollback(..)
                | Commands::Replace(..)
                | Commands::Restore(..)
        )
    {
        return Err("--allow-destructive is not valid for this command".to_string());
    }
    if allow_execution && !matches!(command, Commands::Validate(..)) {
        return Err("--allow-execution is valid only for `validate`".to_string());
    }
    if run_validation && !matches!(command, Commands::Validate(..) | Commands::Recover(..)) {
        return Err("--run is valid only for `validate` and `recover`".to_string());
    }
    if !matches!(command, Commands::Mcp { .. }) && mcp_doctor {
        return Err("--doctor is valid only for `mcp`".to_string());
    }
    if allow_mcp_new_output && !matches!(command, Commands::Mcp { stdio: true, .. }) {
        return Err("--allow-new-output is valid only with `mcp --stdio`".to_string());
    }
    if matches!(command, Commands::Mcp { stdio: true, .. }) && json {
        return Err(
            "--json cannot be used with `mcp --stdio` because stdout carries protocol messages"
                .to_string(),
        );
    }
    if matches!(command, Commands::Mcp { stdio: true, .. }) && mcp_doctor {
        return Err("choose either `mcp --stdio` or `mcp --doctor`, not both".to_string());
    }
    Ok(Some(command))
}

fn command_name_requires_json_only(command: &Commands) -> bool {
    matches!(
        command,
        Commands::Init(..)
            | Commands::Analyze(..)
            | Commands::Parse(..)
            | Commands::Compare(..)
            | Commands::Languages
            | Commands::Targets
            | Commands::Frameworks
            | Commands::Compatibility(..)
            | Commands::SpecValidate(..)
            | Commands::Doctor(..)
            | Commands::ToolchainsList
            | Commands::ToolchainsDoctor
            | Commands::ToolchainsInstall(..)
            | Commands::CacheStats(..)
            | Commands::CacheInspect(..)
            | Commands::JobsList(..)
            | Commands::JobsStatus(..)
            | Commands::JobsCancel(..)
            | Commands::Approve(..)
            | Commands::Mcp { .. }
            | Commands::Sbom
            | Commands::Version
            | Commands::LicenseReport
    )
}

fn print_json<T: Serialize>(value: &T) {
    match serde_json::to_string_pretty(value) {
        Ok(text) => println!("{text}"),
        Err(error) => {
            eprintln!("failed to serialize JSON output: {error}");
            std::process::exit(EXIT_INTERNAL_ERROR);
        }
    }
}

fn project_file_changes_json(changes: ProjectFileChanges) -> serde_json::Value {
    serde_json::json!({
        "added_count": changes.added_count,
        "removed_count": changes.removed_count,
        "modified_count": changes.modified_count,
        "unchanged_count": changes.unchanged_count,
        "added_paths": changes.added_paths,
        "removed_paths": changes.removed_paths,
        "modified_paths": changes.modified_paths,
        "paths_truncated": changes.paths_truncated
    })
}

fn split_csv(value: Option<&str>) -> Vec<String> {
    value
        .map(|text| {
            text.split(',')
                .map(|part| part.trim().to_string())
                .filter(|part| !part.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Map a user-facing target name (`python`, `rust-module`, `go`, ...) to a
/// version-2 output entry with a confined directory.
fn output_spec_for_target_name(name: &str) -> Result<universal_config::OutputSpec, String> {
    let normalized = name.trim().to_ascii_lowercase();
    let (id, language, framework, directory) = match normalized.as_str() {
        "python" | "python-dataclasses" | "python/module" => {
            ("python", "python", "dataclasses", "python")
        }
        "python-pydantic" => ("python-pydantic", "python", "pydantic", "python-pydantic"),
        "rust" | "rust-module" => ("rust", "rust", "module", "rust"),
        "rust-dto" | "rust-struct" => ("rust-dto", "rust", "dto", "rust-dto"),
        "go" | "go-module" => ("go", "go", "module", "go"),
        other if other.starts_with("plugin:") => {
            let plugin = other.trim_start_matches("plugin:").to_string();
            return Ok(universal_config::OutputSpec {
                id: format!("plugin-{plugin}"),
                language: "plugin".to_string(),
                framework: Some(other.to_string()),
                platform: None,
                profile: None,
                directory: format!("plugin-{plugin}"),
                options: BTreeMap::new(),
            });
        }
        other => {
            return Err(format!(
                "unsupported target `{other}`; expected one of python, rust, go, python-pydantic or plugin:<id>"
            ))
        }
    };
    Ok(universal_config::OutputSpec {
        id: id.to_string(),
        language: language.to_string(),
        framework: Some(framework.to_string()),
        platform: None,
        profile: None,
        directory: directory.to_string(),
        options: BTreeMap::new(),
    })
}

fn compatibility_report(source: &str, target: &str) -> (&'static str, &'static str) {
    if source.eq_ignore_ascii_case("python") && target.eq_ignore_ascii_case("rust-module") {
        return (
            "partial",
            "Typed Python modules within the documented semantic subset convert to a Rust module; inheritance, exceptions, async and dynamic constructs are refused.",
        );
    }
    if source.eq_ignore_ascii_case("python") && target.eq_ignore_ascii_case("go-module") {
        return (
            "partial",
            "Typed Python modules within the documented semantic subset convert to a Go package; unsupported constructs are refused with diagnostics.",
        );
    }
    if source.eq_ignore_ascii_case("typescript") {
        if target.eq_ignore_ascii_case("python-pydantic") {
            return (
                "partial",
                "Supported only for exported interface declarations with string, number, boolean, primitive arrays, and optional properties. Unsupported properties block conversion.",
            );
        }
        if target.eq_ignore_ascii_case("rust-struct") {
            return (
                "partial",
                "Supported only for exported interfaces with string, number, boolean, primitive arrays, and optional properties. Unsupported types or Rust-unrepresentable identifiers block conversion.",
            );
        }
        if target.eq_ignore_ascii_case("python-dataclasses") {
            return (
                "partial",
                "Exported interfaces, type aliases, enums, and typed functions within the documented semantic subset convert to Python dataclasses; unsupported constructs block conversion.",
            );
        }
        if target.eq_ignore_ascii_case("rust-module") {
            return (
                "partial",
                "Exported interfaces, type aliases, enums, and typed functions within the documented semantic subset convert to a Rust module; unsupported constructs block conversion.",
            );
        }
        if target.eq_ignore_ascii_case("go-module") {
            return (
                "partial",
                "Exported interfaces, type aliases, enums, and typed functions within the documented semantic subset convert to a Go package; unsupported constructs block conversion.",
            );
        }
    }
    if source.eq_ignore_ascii_case("rust")
        && matches!(
            target.to_ascii_lowercase().as_str(),
            "python-dataclasses" | "rust-module" | "go-module"
        )
    {
        return (
            "partial",
            "Typed Rust modules within the documented semantic subset convert to the requested module target; macros, traits/generics and other unmodeled constructs are refused with diagnostics.",
        );
    }
    if matches!(
        source.to_ascii_lowercase().as_str(),
        "javascript" | "js" | "go" | "java"
    ) && matches!(
        target.to_ascii_lowercase().as_str(),
        "python-dataclasses" | "rust-module" | "go-module"
    ) {
        return (
            "partial",
            "Typed modules within the documented semantic subset convert to the requested module target; untyped or unsupported constructs block conversion.",
        );
    }
    (
        "unsupported",
        "No semantics-preserving source-to-target plugin is implemented for this pair.",
    )
}

/// The one advertised list of partial structural conversion pairs, shared by
/// the CLI and every MCP catalog so the two interfaces cannot drift apart.
fn partial_conversion_pairs() -> serde_json::Value {
    serde_json::json!([
        {"source":"typescript-interfaces","target":"python-pydantic","status":"partial"},
        {"source":"typescript-interfaces","target":"rust-struct","status":"partial"},
        {"source":"typescript-modules","target":"python-dataclasses","status":"partial"},
        {"source":"typescript-modules","target":"rust-module","status":"partial"},
        {"source":"typescript-modules","target":"go-module","status":"partial"},
        {"source":"python-modules","target":"rust-module","status":"partial"},
        {"source":"python-modules","target":"go-module","status":"partial"},
        {"source":"python-modules","target":"python-dataclasses","status":"partial"},
        {"source":"javascript-modules","target":"python-dataclasses","status":"partial"},
        {"source":"javascript-modules","target":"rust-module","status":"partial"},
        {"source":"javascript-modules","target":"go-module","status":"partial"},
        {"source":"go-modules","target":"python-dataclasses","status":"partial"},
        {"source":"go-modules","target":"rust-module","status":"partial"},
        {"source":"go-modules","target":"go-module","status":"partial"},
        {"source":"java-modules","target":"python-dataclasses","status":"partial"},
        {"source":"java-modules","target":"rust-module","status":"partial"},
        {"source":"java-modules","target":"go-module","status":"partial"},
        {"source":"rust-modules","target":"python-dataclasses","status":"partial"},
        {"source":"rust-modules","target":"rust-module","status":"partial"},
        {"source":"rust-modules","target":"go-module","status":"partial"},
        {"source":"c-modules","target":"python-dataclasses","status":"partial"},
        {"source":"c-modules","target":"rust-module","status":"partial"},
        {"source":"c-modules","target":"go-module","status":"partial"},
        {"source":"cpp-modules","target":"python-dataclasses","status":"partial"},
        {"source":"cpp-modules","target":"rust-module","status":"partial"},
        {"source":"cpp-modules","target":"go-module","status":"partial"},
        {"source":"csharp-modules","target":"python-dataclasses","status":"partial"},
        {"source":"csharp-modules","target":"rust-module","status":"partial"},
        {"source":"csharp-modules","target":"go-module","status":"partial"},
        {"source":"kotlin-modules","target":"python-dataclasses","status":"partial"},
        {"source":"kotlin-modules","target":"rust-module","status":"partial"},
        {"source":"kotlin-modules","target":"go-module","status":"partial"},
        {"source":"dart-modules","target":"python-dataclasses","status":"partial"},
        {"source":"dart-modules","target":"rust-module","status":"partial"},
        {"source":"dart-modules","target":"go-module","status":"partial"},
        {"source":"swift-modules","target":"python-dataclasses","status":"partial"},
        {"source":"swift-modules","target":"rust-module","status":"partial"},
        {"source":"swift-modules","target":"go-module","status":"partial"},
        {"source":"scala-modules","target":"python-dataclasses","status":"partial"},
        {"source":"scala-modules","target":"rust-module","status":"partial"},
        {"source":"scala-modules","target":"go-module","status":"partial"},
        {"source":"zig-modules","target":"python-dataclasses","status":"partial"},
        {"source":"zig-modules","target":"rust-module","status":"partial"},
        {"source":"zig-modules","target":"go-module","status":"partial"},
        {"source":"php-modules","target":"python-dataclasses","status":"partial"},
        {"source":"php-modules","target":"rust-module","status":"partial"},
        {"source":"php-modules","target":"go-module","status":"partial"},
        {"source":"vbnet-modules","target":"python-dataclasses","status":"partial"},
        {"source":"vbnet-modules","target":"rust-module","status":"partial"},
        {"source":"vbnet-modules","target":"go-module","status":"partial"},
        {"source":"objective-c-modules","target":"python-dataclasses","status":"partial"},
        {"source":"objective-c-modules","target":"rust-module","status":"partial"},
        {"source":"objective-c-modules","target":"go-module","status":"partial"}
    ])
}

fn partial_conversion_pair_ids() -> Vec<String> {
    partial_conversion_pairs()
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|pair| {
            Some(format!(
                "{}->{}",
                pair["source"].as_str()?,
                pair["target"].as_str()?
            ))
        })
        .collect()
}

/// Semantic frontends and their honest support level.
fn implemented_frontends() -> serde_json::Value {
    serde_json::json!([
        {"id":"typescript","status":"partial","notes":"Exported interfaces, type aliases, enums and typed functions with scope resolution; unsupported constructs block conversion."},
        {"id":"python","status":"partial","notes":"Typed modules, classes, dataclasses, enums and control flow; dynamic constructs are refused with location diagnostics."},
        {"id":"javascript","status":"partial","notes":"JSDoc-typed .js/.mjs through the TypeScript lowering; untyped JavaScript is refused."},
        {"id":"go","status":"partial","notes":"Typed Go subset with pointer receivers; unsupported constructs block conversion."},
        {"id":"java","status":"partial","notes":"Typed Java subset (classes, enums, fields, methods, constructors, control flow, primitives and String); packages, imports, generics, inheritance, interfaces, lambdas, arrays, null and exceptions are refused with location diagnostics."},
        {"id":"rust","status":"partial","notes":"Typed Rust subset through the builtin-rust frontend; macros, traits/generics and other unmodeled constructs are refused with location diagnostics."},
        {"id":"c","status":"partial","notes":"Typed C subset through the builtin-c frontend (functions, primitives, const char*, file-scope consts); pointers, arrays, structs, macros and other unmodeled constructs are refused with location diagnostics."},
        {"id":"cpp","status":"partial","notes":"Typed C++ subset through the builtin-cpp frontend (free functions, primitives, std::string by value or const&); classes, namespaces, templates, pointers and other unmodeled constructs are refused with location diagnostics."},
        {"id":"csharp","status":"partial","notes":"Typed C# subset through the builtin-csharp frontend (static classes and methods, const fields, primitives and string); namespaces, instance members, generics and other unmodeled constructs are refused with location diagnostics."},
        {"id":"kotlin","status":"partial","notes":"Typed Kotlin subset through the builtin-kotlin frontend (top-level functions, const val constants, primitives, String and nullable types, integer ranges); packages, imports, classes, lambdas, generics, string templates and other unmodeled constructs are refused with location diagnostics."},
        {"id":"dart","status":"partial","notes":"Typed Dart subset through the builtin-dart frontend (top-level functions, const constants, primitives, String and nullable types, arrow bodies); libraries, imports, classes, lambdas, generics, string interpolation and other unmodeled constructs are refused with location diagnostics."},
        {"id":"swift","status":"partial","notes":"Typed Swift subset through the builtin-swift frontend (top-level functions, let constants, primitives, String and optional types, integer ranges); imports, types, closures, generics, optional binding, string interpolation and other unmodeled constructs are refused with location diagnostics."},
        {"id":"scala","status":"partial","notes":"Typed Scala subset through the builtin-scala frontend (single-object functions, val constants, primitives and String, integer ranges, block tails); packages, classes, generics, lambdas, pattern matching, string interpolation and other unmodeled constructs are refused with location diagnostics."},
        {"id":"zig","status":"partial","notes":"Typed Zig subset through the builtin-zig frontend (top-level functions, const constants, primitives, bool and []const u8 strings, integer ranges, @rem); structs, comptime, pointers, other @builtins and other unmodeled constructs are refused with location diagnostics."},
        {"id":"php","status":"partial","notes":"Typed PHP subset through the builtin-php frontend (typed functions, const constants, primitives and string, inferred locals, ternary); classes, closures, arrays, interpolation, echo and other unmodeled constructs are refused with location diagnostics."},
        {"id":"vbnet","status":"partial","notes":"Typed VB.NET subset through the builtin-vbnet frontend (single-Module Functions, Const fields, primitives and String, inclusive For loops, Mod); classes, Subs in the subset, generics, lambdas, Select Case, Try and other unmodeled constructs are refused with location diagnostics."},
        {"id":"objective-c","status":"partial","notes":"Typed Objective-C subset through the builtin-objective-c frontend (file-scope functions, static const constants, primitives, BOOL and NSString strings); classes, message sends, blocks, literals, pointers other than string pointers and other unmodeled constructs are refused with location diagnostics."}
    ])
}

/// The module conversion targets implemented by the pipeline.
fn module_conversion_targets() -> serde_json::Value {
    serde_json::json!([
        {"id":"python-dataclasses","language":"python","status":"partial"},
        {"id":"rust-module","language":"rust","status":"partial"},
        {"id":"go-module","language":"go","status":"partial"}
    ])
}

#[derive(Debug, Clone)]
struct LockedPackage {
    name: String,
    version: String,
    /// `source` from the lockfile; `None` for workspace members.
    source: Option<String>,
    checksum: Option<String>,
    source_kind: &'static str,
    dependencies: Vec<String>,
    bom_ref: String,
}

/// Deterministic CycloneDX serial number derived from the lockfile, so the
/// SBOM stays reproducible for the same dependency graph. Consumers such as
/// `actions/attest` require the field to be present.
fn sbom_serial_number(lock_text: &str) -> String {
    let digest = Sha256::digest(lock_text.as_bytes());
    let mut uuid = [0u8; 16];
    uuid.copy_from_slice(&digest[..16]);
    uuid[6] = (uuid[6] & 0x0f) | 0x50;
    uuid[8] = (uuid[8] & 0x3f) | 0x80;
    let hex = uuid
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Percent-encodes one purl path segment as the purl specification requires.
/// Unreserved characters (`A-Z a-z 0-9 . - _ ~`) stay literal; `:` is kept in a
/// version segment because the spec allows it there. Every other byte (including
/// each byte of a non-ASCII UTF-8 sequence) becomes `%XX`, so a package name
/// containing `@`, `#`, `?`, `/` or `%` cannot change the purl's meaning.
fn purl_encode_segment(value: &str, allow_colon: bool) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        let literal = byte.is_ascii_alphanumeric()
            || matches!(byte, b'.' | b'-' | b'_' | b'~')
            || (allow_colon && byte == b':');
        if literal {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// purl of one locked Cargo package: `pkg:cargo/<name>@<version>` with each
/// component encoded separately.
fn cargo_purl(name: &str, version: &str) -> String {
    format!(
        "pkg:cargo/{}@{}",
        purl_encode_segment(name, false),
        purl_encode_segment(version, true)
    )
}

/// Index of the SBOM root: the workspace `universal-cli` package at this
/// build's version. An entry with the same name and version but a lockfile
/// `source` is a different package (registry or git), and duplicate workspace
/// entries are ambiguous, so both cases are refused instead of picked.
fn select_sbom_root(packages: &[LockedPackage]) -> Result<usize, String> {
    let mut candidates = packages.iter().enumerate().filter(|(_, package)| {
        package.name == "universal-cli"
            && package.version == env!("CARGO_PKG_VERSION")
            && package.source.is_none()
    });
    match (candidates.next(), candidates.next()) {
        (Some((index, _)), None) => Ok(index),
        (None, _) => {
            Err("Cargo.lock does not contain this universal-cli workspace package".to_string())
        }
        (Some(_), Some(_)) => {
            Err("Cargo.lock contains more than one universal-cli workspace package".to_string())
        }
    }
}

fn generate_sbom() -> Result<serde_json::Value, String> {
    let lock_text = include_str!("../../../Cargo.lock");
    let lock: toml::Value = toml::from_str(lock_text)
        .map_err(|error| format!("embedded Cargo.lock is invalid: {error}"))?;
    let package_values = lock
        .get("package")
        .and_then(toml::Value::as_array)
        .ok_or_else(|| "embedded Cargo.lock has no package list".to_string())?;
    let mut packages = Vec::with_capacity(package_values.len());
    for package in package_values {
        let name = package
            .get("name")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| "Cargo.lock package has no name".to_string())?
            .to_string();
        let version = package
            .get("version")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("Cargo.lock package {name} has no version"))?
            .to_string();
        let source = package
            .get("source")
            .and_then(toml::Value::as_str)
            .unwrap_or("");
        let source_field = package
            .get("source")
            .and_then(toml::Value::as_str)
            .map(str::to_string);
        let source_kind = if source.starts_with("registry+") {
            "registry"
        } else if source.starts_with("git+") {
            "git"
        } else if source.is_empty() {
            "workspace"
        } else {
            "other"
        };
        let checksum = package
            .get("checksum")
            .and_then(toml::Value::as_str)
            .map(str::to_string);
        if checksum.as_ref().is_some_and(|value| {
            value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) {
            return Err(format!(
                "Cargo.lock package {name} has an invalid SHA-256 checksum"
            ));
        }
        let dependencies = package
            .get("dependencies")
            .and_then(toml::Value::as_array)
            .map(|dependencies| {
                dependencies
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let source_identity = package
            .get("source")
            .and_then(toml::Value::as_str)
            .unwrap_or("workspace");
        let identity = format!("{name}\0{version}\0{source_identity}");
        let digest = Sha256::digest(identity.as_bytes());
        let digest_hex = digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        packages.push(LockedPackage {
            bom_ref: format!("urn:universal:cargo:{digest_hex}"),
            name,
            version,
            source: source_field,
            checksum,
            source_kind,
            dependencies,
        });
    }

    // The root must be the workspace package, not merely a package that
    // happens to share its name and version: a lockfile entry with the same
    // identity but a registry/git source is a different package. Duplicate
    // workspace entries are ambiguous and refused rather than picked.
    let root_index = select_sbom_root(&packages)?;
    let mut packages_by_name = BTreeMap::<&str, Vec<usize>>::new();
    for (index, package) in packages.iter().enumerate() {
        packages_by_name
            .entry(&package.name)
            .or_default()
            .push(index);
    }

    let mut included = std::collections::BTreeSet::new();
    let mut pending = vec![root_index];
    while let Some(index) = pending.pop() {
        if !included.insert(index) {
            continue;
        }
        for dependency in &packages[index].dependencies {
            let mut parts = dependency.split_whitespace();
            let Some(name) = parts.next() else {
                continue;
            };
            let Some(candidates) = packages_by_name.get(name) else {
                continue;
            };
            let version = parts
                .next()
                .filter(|value| value.chars().next().is_some_and(|c| c.is_ascii_digit()));
            pending.extend(candidates.iter().copied().filter(|candidate| {
                version.is_none_or(|version| packages[*candidate].version == version)
            }));
        }
    }

    let component = |package: &LockedPackage| {
        let mut component = serde_json::json!({
            "type": "library",
            "bom-ref": package.bom_ref,
            "name": package.name,
            "version": package.version,
            "purl": cargo_purl(&package.name, &package.version),
            "properties": [
                {"name":"universal:cargo-source-kind","value":package.source_kind}
            ]
        });
        if let Some(checksum) = &package.checksum {
            component["hashes"] = serde_json::json!([{
                "alg":"SHA-256",
                "content":checksum
            }]);
        }
        component
    };

    let root_package = &packages[root_index];
    let components = included
        .iter()
        .copied()
        .filter(|index| *index != root_index)
        .map(|index| component(&packages[index]))
        .collect::<Vec<_>>();
    let mut dependency_relationships = Vec::with_capacity(included.len());
    for index in &included {
        let package = &packages[*index];
        let mut depends_on = std::collections::BTreeSet::new();
        for dependency in &package.dependencies {
            let mut parts = dependency.split_whitespace();
            let Some(name) = parts.next() else {
                continue;
            };
            let Some(candidates) = packages_by_name.get(name) else {
                continue;
            };
            let version = parts
                .next()
                .filter(|value| value.chars().next().is_some_and(|c| c.is_ascii_digit()));
            for candidate in candidates.iter().copied().filter(|candidate| {
                included.contains(candidate)
                    && version.is_none_or(|version| packages[*candidate].version == version)
            }) {
                depends_on.insert(packages[candidate].bom_ref.clone());
            }
        }
        dependency_relationships.push(serde_json::json!({
            "ref": package.bom_ref,
            "dependsOn": depends_on
        }));
    }

    Ok(serde_json::json!({
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "serialNumber": sbom_serial_number(lock_text),
        "version": 1,
        "metadata": {
            "component": {
                "type": "application",
                "bom-ref": root_package.bom_ref,
                "name": "universal",
                "version": env!("CARGO_PKG_VERSION"),
                "licenses": [{"license":{"id":env!("CARGO_PKG_LICENSE")}}],
                "purl": cargo_purl("universal-cli", env!("CARGO_PKG_VERSION"))
            },
            "properties": [
                {"name":"universal:lockfile-version","value":lock.get("version").and_then(toml::Value::as_integer).unwrap_or_default().to_string()},
                {"name":"universal:lockfile-sha256","value":format!("{:x}", Sha256::digest(lock_text.as_bytes()))}
            ]
        },
        "components": components,
        "dependencies": dependency_relationships
    }))
}

fn resolve_path(path: Option<PathBuf>) -> PathBuf {
    path.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn default_scaffold_output(project: &Path) -> PathBuf {
    let parent = project.parent().unwrap_or_else(|| Path::new("."));
    let name = project
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("project");
    parent.join(format!("{name}-universal-output"))
}

fn main() {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("failed to initialize runtime: {error}");
            std::process::exit(EXIT_INTERNAL_ERROR);
        }
    };
    if let Err((code, message)) = runtime.block_on(run()) {
        eprintln!("error: {message}");
        std::process::exit(code);
    }
}

async fn run() -> Result<(), (i32, String)> {
    let command = parse_cli().map_err(|message| (EXIT_INVALID_ARGUMENT, message))?;
    let app = UniversalApplication;
    match command {
        None => run_wizard(&app),
        Some(Commands::Init(path, json, editor)) => {
            run_init(&app, resolve_path(path), json, editor)
        }
        Some(Commands::Analyze(path, json)) => {
            let analysis = app
                .analyze(&resolve_path(path))
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            if json {
                print_json(&analysis);
            } else {
                print_human_analysis(&analysis.data);
            }
            Ok(())
        }
        Some(Commands::Projects(path, json)) => {
            let analysis = app
                .analyze(&resolve_path(path))
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            let root = analysis.data.root;
            let candidates = analysis.data.candidate_projects;
            let workspace_members = analysis.data.workspace_members;
            let local_dependency_edges = analysis.data.local_dependency_edges;
            if json {
                print_json(&serde_json::json!({
                    "ok": true,
                    "status": "listed",
                    "schema_version": 1,
                    "root": root,
                    "projects": candidates,
                    "workspace_members": workspace_members,
                    "local_dependency_edges": local_dependency_edges
                }));
            } else {
                println!("Project candidates under {root}:");
                for project in candidates {
                    println!("  - {project}");
                }
                if !workspace_members.is_empty() {
                    println!("Declared workspace members:");
                    for member in workspace_members {
                        println!("  - {member}");
                    }
                }
            }
            Ok(())
        }
        Some(Commands::Parse(path, json)) => {
            let report = app
                .parse_typescript_syntax(&resolve_path(path))
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            if json {
                print_json(&report);
            } else {
                println!("Syntax-only TypeScript/TSX parse: semantic analysis = false");
                for file in &report.data.files {
                    println!(
                        "  - {} ({}, {} syntax error(s))",
                        file.path, file.language, file.syntax_errors
                    );
                }
            }
            Ok(())
        }
        Some(Commands::Languages) => {
            print_json(&serde_json::json!({
                "schema_version": 1,
                "implemented_frontends": implemented_frontends(),
                "recognizable_extensions": ["c", "cpp", "csharp", "go", "java", "javascript", "kotlin", "python", "rust", "swift", "typescript"],
                "warning": "Extension-based identification is not semantic parsing or conversion support."
            }));
            Ok(())
        }
        Some(Commands::Targets) => {
            print_json(&serde_json::json!({
                "schema_version": 1,
                "targets": [
                    {"id":"react-typescript-scaffold","kind":"scaffold","language":"typescript","framework":"react","status":"implemented"},
                    {"id":"python-fastapi-scaffold","kind":"scaffold","language":"python","framework":"fastapi","status":"implemented"}
                ],
                "module_conversion_targets": module_conversion_targets(),
                "partial_structural_conversion_pairs": partial_conversion_pairs()
            }));
            Ok(())
        }
        Some(Commands::Frameworks) => {
            println!("Implemented scaffolds: react + typescript; fastapi + python");
            Ok(())
        }
        Some(Commands::Plugins) => {
            let dynamic =
                dynamic_plugins_value().map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?;
            print_json(&serde_json::json!({
                "ok": true,
                "status": "listed",
                "schema_version": 1,
                "plugins": app.list_plugins(),
                "dynamic_plugins": dynamic
            }));
            Ok(())
        }
        Some(Commands::PluginInstall(bundle, allowed, confirmation)) => {
            let store = plugin_store().map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?;
            let replace = if allowed {
                if confirmation.as_deref() != Some("UNIVERSAL-PLUGIN-REPLACE-CONFIRMED") {
                    return Err((
                        EXIT_INVALID_ARGUMENT,
                        "--confirm UNIVERSAL-PLUGIN-REPLACE-CONFIRMED is required with --allow-destructive"
                            .to_string(),
                    ));
                }
                true
            } else {
                if confirmation.is_some() {
                    return Err((
                        EXIT_INVALID_ARGUMENT,
                        "--confirm requires --allow-destructive for plugin installation"
                            .to_string(),
                    ));
                }
                false
            };
            let installed = store
                .install(&bundle, replace)
                .map_err(|error| match error {
                    universal_plugin_runtime::PluginRuntimeError::AlreadyInstalled(_) => {
                        (EXIT_OUTPUT_CONFLICT, error.to_string())
                    }
                    universal_plugin_runtime::PluginRuntimeError::Unsupported(_) => {
                        (EXIT_UNSUPPORTED, error.to_string())
                    }
                    _ => (EXIT_FAILED_PREFLIGHT, error.to_string()),
                })?;
            print_json(&serde_json::json!({
                "ok": true,
                "status": "installed",
                "schema_version": 1,
                "plugin": installed.manifest,
                "directory": installed.directory
            }));
            Ok(())
        }
        Some(Commands::PluginRemove(plugin_id, allowed, confirmation)) => {
            if !allowed {
                return Err((
                    EXIT_INVALID_ARGUMENT,
                    "--allow-destructive is required to remove an installed plugin".to_string(),
                ));
            }
            if confirmation.as_deref() != Some("UNIVERSAL-PLUGIN-REMOVE-CONFIRMED") {
                return Err((
                    EXIT_INVALID_ARGUMENT,
                    "--confirm UNIVERSAL-PLUGIN-REMOVE-CONFIRMED is required".to_string(),
                ));
            }
            let store = plugin_store().map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?;
            store.remove(&plugin_id).map_err(|error| match error {
                universal_plugin_runtime::PluginRuntimeError::NotFound(_) => {
                    (EXIT_UNSUPPORTED, error.to_string())
                }
                _ => (EXIT_FAILED_PREFLIGHT, error.to_string()),
            })?;
            print_json(&serde_json::json!({
                "ok": true,
                "status": "removed",
                "schema_version": 1,
                "plugin_id": plugin_id
            }));
            Ok(())
        }
        Some(Commands::PluginRollback(plugin_id, allowed, confirmation)) => {
            if !allowed {
                return Err((
                    EXIT_INVALID_ARGUMENT,
                    "--allow-destructive is required to roll back an installed plugin".to_string(),
                ));
            }
            if confirmation.as_deref() != Some("UNIVERSAL-PLUGIN-ROLLBACK-CONFIRMED") {
                return Err((
                    EXIT_INVALID_ARGUMENT,
                    "--confirm UNIVERSAL-PLUGIN-ROLLBACK-CONFIRMED is required".to_string(),
                ));
            }
            let store = plugin_store().map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?;
            let rolled_back = store.rollback(&plugin_id).map_err(|error| match error {
                universal_plugin_runtime::PluginRuntimeError::NotFound(_) => {
                    (EXIT_UNSUPPORTED, error.to_string())
                }
                _ => (EXIT_FAILED_PREFLIGHT, error.to_string()),
            })?;
            print_json(&serde_json::json!({
                "ok": true,
                "status": "rolled-back",
                "schema_version": 1,
                "plugin": rolled_back.manifest,
                "directory": rolled_back.directory
            }));
            Ok(())
        }
        Some(Commands::PluginConformance(plugin_id)) => {
            let store = plugin_store().map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?;
            let plugins = store
                .discover()
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            let plugin = plugins
                .into_iter()
                .find(|plugin| plugin.manifest.id == plugin_id)
                .ok_or((
                    EXIT_UNSUPPORTED,
                    format!("plugin `{plugin_id}` is not installed"),
                ))?;
            let mut process = universal_plugin_runtime::PluginRunner::open(
                &plugin,
                universal_plugin_runtime::DEFAULT_PLUGIN_REQUEST_TIMEOUT,
            )
            .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            let report = process
                .request("conformance.run", None)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            process
                .shutdown()
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            let failed = report["cases"]
                .as_array()
                .map(|cases| {
                    cases
                        .iter()
                        .any(|case| case["passed"].as_bool() != Some(true))
                })
                .unwrap_or(true);
            print_json(&serde_json::json!({
                "ok": !failed,
                "status": if failed { "conformance-failed" } else { "conformance-passed" },
                "schema_version": 1,
                "plugin_id": plugin_id,
                "report": report
            }));
            if failed {
                return Err((
                    EXIT_VALIDATION_FAILURE,
                    "plugin conformance suite reported failures".to_string(),
                ));
            }
            Ok(())
        }
        Some(Commands::PluginInfo(plugin_id)) => {
            if let Some(plugin) = app
                .list_plugins()
                .into_iter()
                .find(|plugin| plugin.id == plugin_id)
            {
                print_json(&serde_json::json!({
                    "ok": true,
                    "status": "retrieved",
                    "schema_version": 1,
                    "plugin": plugin
                }));
                return Ok(());
            }
            let dynamic =
                dynamic_plugins_value().map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?;
            let plugin = dynamic
                .into_iter()
                .find(|plugin| plugin["id"].as_str() == Some(plugin_id.as_str()))
                .ok_or((
                    EXIT_UNSUPPORTED,
                    format!("plugin `{plugin_id}` is not registered"),
                ))?;
            print_json(&serde_json::json!({
                "ok": true,
                "status": "retrieved",
                "schema_version": 1,
                "plugin": plugin
            }));
            Ok(())
        }
        Some(Commands::Compare(first, second, json)) => {
            let a = app
                .analyze(&first)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            let b = app
                .analyze(&second)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            let file_changes = compare_project_files(&first, &second)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            let value = serde_json::json!({
                "ok": true,
                "status": "compared",
                "schema_version": 1,
                "path_a": a.data.root,
                "path_b": b.data.root,
                "languages_a": a.data.languages,
                "languages_b": b.data.languages,
                "frameworks_a": a.data.frameworks,
                "frameworks_b": b.data.frameworks,
                "dependencies_a": a.data.dependencies,
                "dependencies_b": b.data.dependencies,
                "file_changes": project_file_changes_json(file_changes)
            });
            if json {
                print_json(&value);
            } else {
                println!("UNIVERSAL project comparison");
                println!("Path A: {}", value["path_a"]);
                println!("Path B: {}", value["path_b"]);
                println!("Dependencies A: {}", value["dependencies_a"]);
                println!("Dependencies B: {}", value["dependencies_b"]);
                println!(
                    "File changes: {} added, {} removed, {} modified, {} unchanged",
                    value["file_changes"]["added_count"],
                    value["file_changes"]["removed_count"],
                    value["file_changes"]["modified_count"],
                    value["file_changes"]["unchanged_count"]
                );
                if value["file_changes"]["paths_truncated"] == true {
                    println!("Change path samples are truncated to 100 per category.");
                }
            }
            Ok(())
        }
        Some(Commands::Inventory(path, json)) => {
            let inventory = universal_project::read_project_inventory(&resolve_path(path))
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            if json {
                print_json(&serde_json::json!({
                    "ok": true,
                    "status": "inventoried",
                    "data": inventory.to_json()
                }));
            } else {
                println!("Project inventory: {}", inventory.project_root.path);
                println!("  Fingerprint: {}", inventory.fingerprint);
                println!("  Components: {}", inventory.components.len());
                for component in &inventory.components {
                    println!(
                        "    - {} ({}, root: {})",
                        component.id,
                        component.kind,
                        if component.root.is_empty() {
                            "."
                        } else {
                            &component.root
                        }
                    );
                }
                println!("  Language groups:");
                for group in &inventory.language_groups {
                    println!(
                        "    - {} [{}] files={} frontend={}",
                        group.language,
                        group.id,
                        group.files.len(),
                        group.frontend_status
                    );
                }
                let translatable = inventory
                    .files
                    .iter()
                    .filter(|file| file.translatable)
                    .count();
                println!(
                    "  Files: {} total, {} convertible, {} diagnostics",
                    inventory.files.len(),
                    translatable,
                    inventory.diagnostics.len()
                );
            }
            Ok(())
        }
        Some(Commands::Compatibility(args)) => {
            if let Some(inventory_path) = &args.inventory {
                let inventory = universal_project::read_project_inventory(&resolve_path(Some(
                    inventory_path.clone(),
                )))
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
                let mut request = universal_project::SelectionRequest::default();
                if let Some(sources) = &args.sources {
                    let trimmed = sources.trim();
                    if !matches!(trimmed, "" | "all" | "all-supported") {
                        request.languages = split_csv(Some(trimmed));
                    }
                }
                let selection = request
                    .resolve(&inventory)
                    .map_err(|error| (EXIT_INVALID_ARGUMENT, error.to_string()))?;
                let mut outputs = Vec::new();
                for name in &args.targets {
                    outputs.push(
                        output_spec_for_target_name(name)
                            .map_err(|error| (EXIT_INVALID_ARGUMENT, error))?,
                    );
                }
                if outputs.is_empty() {
                    return Err((
                        EXIT_INVALID_ARGUMENT,
                        "--targets is required with --inventory (for example --targets python,rust,go)"
                            .to_string(),
                    ));
                }
                let matrix = universal_application::compatibility_matrix(
                    &inventory,
                    &selection,
                    &outputs,
                    universal_config::UnsupportedSourcePolicy::Fail,
                );
                let decision = universal_application::preflight_decision(
                    &matrix,
                    universal_config::UnsupportedSourcePolicy::Fail,
                );
                if args.json {
                    print_json(&serde_json::json!({
                        "ok": matrix["allows_full_conversion"].as_bool().unwrap_or(false),
                        "status": if matrix["allows_full_conversion"].as_bool().unwrap_or(false) { "compatible" } else { "blocked" },
                        "data": matrix,
                        "preflight": match &decision {
                            Ok(value) => value.clone(),
                            Err(message) => serde_json::json!({"status": "refused", "error": message}),
                        }
                    }));
                } else {
                    println!("Compatibility matrix for {}", inventory.project_root.path);
                    if let Some(cells) = matrix["cells"].as_array() {
                        for cell in cells {
                            println!(
                                "  {} -> {} [{}]: {}",
                                cell["source_language"].as_str().unwrap_or("?"),
                                cell["target_id"].as_str().unwrap_or("?"),
                                cell["output_id"].as_str().unwrap_or("?"),
                                cell["status"].as_str().unwrap_or("?")
                            );
                        }
                    }
                    match &decision {
                        Ok(value) => println!(
                            "Preflight: {}",
                            value["status"].as_str().unwrap_or("compatible")
                        ),
                        Err(message) => println!("Preflight: refused: {message}"),
                    }
                }
                if !matrix["allows_full_conversion"].as_bool().unwrap_or(false) {
                    return Err((
                        EXIT_UNSUPPORTED,
                        "one or more selected source/target pairs are blocked".to_string(),
                    ));
                }
                return Ok(());
            }
            let source = args.source.clone().ok_or((
                EXIT_INVALID_ARGUMENT,
                "usage: universal compatibility <source> <target>".to_string(),
            ))?;
            let target = args.target.clone().ok_or((
                EXIT_INVALID_ARGUMENT,
                "usage: universal compatibility <source> <target>".to_string(),
            ))?;
            let (status, diagnostic) = compatibility_report(&source, &target);
            print_json(&serde_json::json!({
                "ok": status != "unsupported",
                "status": status,
                "source": source,
                "target": target,
                "diagnostic": diagnostic
            }));
            if status == "unsupported" {
                return Err((
                    EXIT_UNSUPPORTED,
                    "unsupported source/target conversion pair".to_string(),
                ));
            }
            Ok(())
        }
        Some(Commands::SpecValidate(file, json)) => match read_spec(&file) {
            Ok(spec) => {
                if json {
                    print_json(&serde_json::json!({
                        "ok": true,
                        "status": "valid",
                        "schema_version": 1,
                        "data": spec
                    }));
                } else {
                    println!("Spec valid: {}", file.display());
                }
                Ok(())
            }
            Err(error) => Err((EXIT_INVALID_ARGUMENT, error.to_string())),
        },
        Some(Commands::Plan(path, spec, output, json, dependency_plugin)) => {
            run_plan(&app, path, spec, output, json, dependency_plugin.as_deref())
        }
        Some(Commands::Preview(path, spec, output, json, dependency_plugin)) => {
            run_preview(&app, path, spec, output, json, dependency_plugin.as_deref())
        }
        Some(Commands::Convert(options)) => run_convert(&app, options),
        Some(Commands::Watch(path, spec, json, once)) => run_watch(&app, path, spec, json, once),
        Some(Commands::Validate(path, json, allow, run, confirmation)) => {
            run_validate(&path, json, allow, run, confirmation.as_deref())
        }
        Some(Commands::Replace(destination, spec_path, allowed, confirmation)) => {
            if !allowed {
                return Err((
                    EXIT_INVALID_ARGUMENT,
                    "--allow-destructive is required".to_string(),
                ));
            }
            let spec = read_spec(&spec_path)
                .map_err(|error| (EXIT_INVALID_ARGUMENT, error.to_string()))?;
            let confirmation = confirmation.ok_or((
                EXIT_INVALID_ARGUMENT,
                "--confirm UNIVERSAL-REPLACE-CONFIRMED is required".to_string(),
            ))?;
            let result = app
                .replace_scaffold(&spec, &destination, &confirmation)
                .map_err(|error| match error {
                    universal_application::ApplicationError::UnsafeOutput(_) => {
                        (EXIT_OUTPUT_CONFLICT, error.to_string())
                    }
                    _ => (EXIT_INTERNAL_ERROR, error.to_string()),
                })?;
            print_json(&result);
            Ok(())
        }
        Some(Commands::Backups(path)) => {
            let parent = resolve_path(path);
            let backups = app
                .list_backups(&parent)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            print_json(&serde_json::json!({
                "ok": true,
                "status": "listed",
                "schema_version": 1,
                "backups": backups
            }));
            Ok(())
        }
        Some(Commands::Recover(path, json, run, confirmation)) => {
            let root = resolve_path(path);
            let report = app
                .recover_transactions(&root, run, confirmation.as_deref())
                .map_err(|error| match error {
                    universal_application::ApplicationError::UnsafeOutput(_) => {
                        (EXIT_OUTPUT_CONFLICT, error.to_string())
                    }
                    _ => (EXIT_FAILED_PREFLIGHT, error.to_string()),
                })?;
            if json {
                print_json(&report);
            } else {
                println!(
                    "{} transaction journal(s) scanned under {}.",
                    report.data.scanned_journals,
                    root.display()
                );
                for record in &report.data.recovered {
                    println!(
                        "  - {} {} ({})",
                        record.transaction_id, record.action, record.phase
                    );
                }
                for record in &report.data.incomplete {
                    println!(
                        "  ! {} requires manual review ({})",
                        record.transaction_id, record.phase
                    );
                }
                if report.data.dry_run {
                    println!(
                        "No changes were made. Re-run with --run --confirm UNIVERSAL-RECOVER-CONFIRMED to recover."
                    );
                }
            }
            Ok(())
        }
        Some(Commands::Report(path, json)) => {
            let root = resolve_path(path);
            let canonical = root.canonicalize().map_err(|error| {
                (
                    EXIT_FAILED_PREFLIGHT,
                    format!("report path unavailable: {error}"),
                )
            })?;
            if !canonical.is_dir() {
                return Err((
                    EXIT_FAILED_PREFLIGHT,
                    "report path must be an existing directory".to_string(),
                ));
            }
            let mut artifacts = serde_json::Map::new();
            let mut names = vec![
                "universal.manifest.json",
                "diagnostics.json",
                "provenance.json",
                "universal-report.md",
            ];
            // Module conversion also writes a project inventory. It is optional
            // because older outputs predate it, and it is read only when present.
            if canonical.join("project-inventory.json").exists() {
                names.push("project-inventory.json");
            }
            for name in names {
                let file = canonical.join(name).canonicalize().map_err(|error| {
                    (
                        EXIT_FAILED_PREFLIGHT,
                        format!("report artifact {name} unavailable: {error}"),
                    )
                })?;
                if !file.starts_with(&canonical) {
                    return Err((
                        EXIT_OUTPUT_CONFLICT,
                        format!("report artifact {name} resolves outside the output"),
                    ));
                }
                let bytes = std::fs::read(&file).map_err(|error| {
                    (
                        EXIT_FAILED_PREFLIGHT,
                        format!("failed to read report artifact {name}: {error}"),
                    )
                })?;
                if bytes.len() > 1024 * 1024 {
                    return Err((
                        EXIT_FAILED_PREFLIGHT,
                        format!("report artifact {name} exceeds the 1 MiB limit"),
                    ));
                }
                let value = if name.ends_with(".json") {
                    serde_json::from_slice(&bytes).unwrap_or_else(|_| {
                        serde_json::Value::String(String::from_utf8_lossy(&bytes).into_owned())
                    })
                } else {
                    serde_json::Value::String(String::from_utf8_lossy(&bytes).into_owned())
                };
                artifacts.insert(name.to_string(), value);
            }
            let output = serde_json::json!({
                "ok": true,
                "status": "retrieved",
                "schema_version": 1,
                "path": canonical,
                "artifacts": artifacts
            });
            if json {
                print_json(&output);
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&output).unwrap_or_else(|_| output.to_string())
                );
            }
            Ok(())
        }
        Some(Commands::History(path)) => {
            let root = resolve_path(path);
            let history = app
                .list_history(&root)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            print_json(&serde_json::json!({
                "ok": true,
                "status": "listed",
                "schema_version": 1,
                "history": history
            }));
            Ok(())
        }
        Some(Commands::Approve(challenge_id, confirmation, json)) => {
            approve_challenge_from_cli(&challenge_id, confirmation.as_deref(), json)
        }
        Some(Commands::JobsList(json)) => {
            let workspace = std::env::current_dir()
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            let root = workspace_storage_root("jobs-v1", &workspace)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?;
            let mut jobs = Vec::new();
            for entry in std::fs::read_dir(&root)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?
            {
                let entry = entry.map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
                if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
                    continue;
                }
                let bytes = std::fs::read(entry.path())
                    .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
                let job = serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|error| {
                    (
                        EXIT_FAILED_PREFLIGHT,
                        format!("job record malformed: {error}"),
                    )
                })?;
                jobs.push(job);
            }
            jobs.sort_by(|left, right| {
                right["created_at_unix_ms"]
                    .as_u64()
                    .cmp(&left["created_at_unix_ms"].as_u64())
            });
            let output = serde_json::json!({
                "ok": true,
                "status": "listed",
                "schema_version": 1,
                "jobs": jobs
            });
            if json {
                print_json(&output);
            } else {
                println!("MCP jobs:");
                for job in jobs {
                    println!(
                        "  - {} {} {}",
                        job["job_id"].as_str().unwrap_or("?"),
                        job["status"].as_str().unwrap_or("?"),
                        job["phase"].as_str().unwrap_or("?")
                    );
                }
            }
            Ok(())
        }
        Some(Commands::JobsStatus(job_id, json)) => {
            let workspace = current_workspace()?;
            let output = read_workspace_job(&workspace, &job_id)?;
            if json {
                print_json(&output);
            } else {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&output).unwrap_or_else(|_| output.to_string())
                );
            }
            Ok(())
        }
        Some(Commands::JobsResult(job_id, json)) => {
            let workspace = current_workspace()?;
            let job = read_workspace_job(&workspace, &job_id)?;
            let output = job_result_value(&job_id, &job)?;
            if json {
                print_json(&output);
            } else if output["ok"].as_bool() == Some(true) {
                println!("Job {job_id} succeeded.");
                println!(
                    "{}",
                    serde_json::to_string_pretty(&output["result"])
                        .unwrap_or_else(|_| output["result"].to_string())
                );
            } else {
                println!(
                    "Job {job_id} {}: {}",
                    output["status"].as_str().unwrap_or("unknown"),
                    output["error"]
                );
            }
            if output["ok"].as_bool() != Some(true) {
                return Err((
                    EXIT_VALIDATION_FAILURE,
                    format!(
                        "job {job_id} did not succeed: {}",
                        output["status"].as_str().unwrap_or("unknown")
                    ),
                ));
            }
            Ok(())
        }
        Some(Commands::JobsCancel(job_id, json)) => {
            let workspace = current_workspace()?;
            let mut job = read_workspace_job(&workspace, &job_id)?;
            if matches!(
                job["status"].as_str(),
                Some("succeeded" | "failed" | "cancelled" | "recovered")
            ) {
                return Err((EXIT_OUTPUT_CONFLICT, "job is already terminal".to_string()));
            }
            request_mcp_job_cancellation(&workspace, &job_id)
                .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
            job["status"] = serde_json::json!("cancelling");
            job["cancellation_requested"] = serde_json::json!(true);
            let bytes = serde_json::to_vec_pretty(&job)
                .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
            let path = workspace_storage_root("jobs-v1", &workspace)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?
                .join(format!("{job_id}.json"));
            write_private_file(&path, &bytes).map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
            if json {
                print_json(&job);
            } else {
                println!("Cancellation requested for job {job_id}.");
            }
            Ok(())
        }
        Some(Commands::Restore(backup, destination, allowed, confirmation)) => {
            if !allowed {
                return Err((
                    EXIT_INVALID_ARGUMENT,
                    "--allow-destructive is required".to_string(),
                ));
            }
            let confirmation = confirmation.ok_or((
                EXIT_INVALID_ARGUMENT,
                "--confirm UNIVERSAL-RESTORE-CONFIRMED is required".to_string(),
            ))?;
            app.restore_backup(&backup, &destination, &confirmation)
                .map_err(|error| match error {
                    universal_application::ApplicationError::UnsafeOutput(_) => {
                        (EXIT_OUTPUT_CONFLICT, error.to_string())
                    }
                    _ => (EXIT_INTERNAL_ERROR, error.to_string()),
                })?;
            print_json(&serde_json::json!({
                "ok": true,
                "status": "restored",
                "schema_version": 1,
                "backup": backup,
                "destination": destination
            }));
            Ok(())
        }
        Some(Commands::Doctor(json)) => run_doctor(json),
        Some(Commands::ToolchainsList | Commands::ToolchainsDoctor) => run_doctor(false),
        Some(Commands::ToolchainsInstall(toolchain_id, json)) => {
            let installation = toolchain_installation_status();
            if json {
                print_json(&serde_json::json!({
                    "ok": false,
                    "schema_version": 1,
                    "toolchain_id": toolchain_id,
                    "installation": installation
                }));
            }
            Err((
                EXIT_UNSUPPORTED,
                format!(
                    "toolchain installation is unavailable for {toolchain_id}; no installer was run: {}",
                    installation["reason"].as_str().unwrap_or("no trusted installer source")
                ),
            ))
        }
        Some(Commands::CacheStats(json)) => run_cache_stats(json),
        Some(Commands::CacheInspect(json)) => run_cache_inspect(json),
        Some(Commands::CacheClear(json, confirmation)) => {
            run_cache_clear(json, confirmation.as_deref())
        }
        Some(Commands::Mcp {
            stdio,
            doctor,
            json,
            allow_new_output,
        }) => {
            if !stdio {
                if doctor {
                    run_mcp_doctor(json)
                } else {
                    Err((
                        EXIT_INVALID_ARGUMENT,
                        "use `universal mcp --stdio` or `universal mcp --doctor`".to_string(),
                    ))
                }
            } else {
                run_mcp(allow_new_output).await
            }
        }
        Some(Commands::Sbom) => {
            let sbom = generate_sbom().map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?;
            print_json(&sbom);
            Ok(())
        }
        Some(Commands::Version) => {
            println!("universal {} (schema 1)", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(Commands::LicenseReport) => {
            print_json(&serde_json::json!({
                "status": "incomplete",
                "policy": "MIT; Apache-2.0; BSD-2-Clause; BSD-3-Clause; ISC; 0BSD; Apache-2.0 WITH LLVM-exception"
            }));
            Ok(())
        }
    }
}

fn print_human_analysis(analysis: &universal_core::ProjectAnalysis) {
    println!("UNIVERSAL project analysis");
    println!("Root: {}", analysis.root);
    println!("Files scanned: {}", analysis.files_scanned);
    println!("Languages:");
    for item in &analysis.languages {
        println!("  - {} ({})", item.name, item.category);
        for evidence in &item.evidence {
            println!(
                "      evidence: {} {} in {} (confidence {})",
                evidence.kind, evidence.value, evidence.path, evidence.confidence
            );
        }
    }
    println!("Frameworks:");
    for item in &analysis.frameworks {
        println!("  - {}", item.name);
        for evidence in &item.evidence {
            println!(
                "      evidence: {} {} in {} (confidence {})",
                evidence.kind, evidence.value, evidence.path, evidence.confidence
            );
        }
    }
    println!("Build tools:");
    for item in &analysis.build_tools {
        println!("  - {}", item.name);
    }
    if !analysis.dependencies.is_empty() {
        println!("Dependencies:");
        for dependency in &analysis.dependencies {
            println!("  - {dependency}");
        }
    }
    let frontends = implemented_frontends();
    let semantic = frontends
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|frontend| frontend["id"].as_str())
        .collect::<Vec<_>>()
        .join(", ");
    println!("Semantic frontends (partial): {semantic}");
    if !analysis.workspace_manifests.is_empty() {
        println!("Workspace manifests:");
        for manifest in &analysis.workspace_manifests {
            println!("  - {manifest}");
        }
    }
    if !analysis.workspace_members.is_empty() {
        println!("Workspace members:");
        for member in &analysis.workspace_members {
            println!("  - {member}");
        }
    }
    if !analysis.local_dependency_edges.is_empty() {
        println!("Local Cargo dependencies:");
        for edge in &analysis.local_dependency_edges {
            println!(
                "  - {} -> {} ({})",
                edge.source_manifest, edge.target_manifest, edge.dependency
            );
        }
    }
}

fn run_init(
    _app: &UniversalApplication,
    path: PathBuf,
    json: bool,
    editor: bool,
) -> Result<(), (i32, String)> {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("universal-project");
    if !path.is_dir() {
        return Err((
            EXIT_FAILED_PREFLIGHT,
            format!("project directory does not exist: {}", path.display()),
        ));
    }
    let file = path.join("universal.project.toml");
    let content = example_spec(name).map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                (
                    EXIT_OUTPUT_CONFLICT,
                    format!("spec already exists: {}", file.display()),
                )
            } else {
                (EXIT_INTERNAL_ERROR, error.to_string())
            }
        })?;
    use std::io::Write;
    output
        .write_all(content.as_bytes())
        .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
    if editor {
        let editor = std::env::var("EDITOR")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| {
                if cfg!(windows) {
                    "notepad.exe".to_string()
                } else {
                    "vi".to_string()
                }
            });
        let result = std::process::Command::new(&editor).arg(&file).status();
        match result {
            Ok(status) if !status.success() => {
                return Err((
                    EXIT_INTERNAL_ERROR,
                    format!("editor exited unsuccessfully: {status}"),
                ));
            }
            Ok(_) => {}
            Err(error) => {
                return Err((
                    EXIT_INTERNAL_ERROR,
                    format!("failed to launch editor `{editor}`: {error}"),
                ));
            }
        }
        if let Err(error) = read_spec(&file) {
            return Err((
                EXIT_INVALID_ARGUMENT,
                format!("edited spec is invalid: {error}"),
            ));
        }
    }
    if json {
        print_json(&serde_json::json!({"ok":true,"status":"created","path":file}));
    } else {
        println!("Created {}", file.display());
    }
    Ok(())
}

struct PreparedPlan {
    analysis: universal_core::ProjectAnalysis,
    spec: universal_core::ArchitectureSpec,
    destination: PathBuf,
    plan: universal_core::Envelope<universal_core::CompilerPlan>,
}

/// Resolves and plans one CLI request. `require_new_destination` is true for
/// commands that would publish output and false for a read-only preview.
fn prepare_plan(
    app: &UniversalApplication,
    path: Option<PathBuf>,
    spec_path: Option<PathBuf>,
    output: Option<PathBuf>,
    dependency_plugin: Option<&str>,
    require_new_destination: bool,
) -> Result<PreparedPlan, (i32, String)> {
    let path = resolve_path(path);
    let spec_path = spec_path.ok_or((
        EXIT_INVALID_ARGUMENT,
        "--spec is required for planning".to_string(),
    ))?;
    let spec = read_spec(&spec_path).map_err(|error| (EXIT_INVALID_ARGUMENT, error.to_string()))?;
    app.validate_supported_spec(&spec)
        .map_err(|error| (EXIT_UNSUPPORTED, error.to_string()))?;
    let destination = match output {
        Some(output) => output,
        None if spec.output_strategy == "separate-destination" => {
            return Err((
                EXIT_INVALID_ARGUMENT,
                "--output is required when output.strategy is separate-destination".to_string(),
            ));
        }
        None => default_scaffold_output(&path),
    };
    if require_new_destination && destination.exists() {
        return Err((
            EXIT_OUTPUT_CONFLICT,
            format!(
                "output destination already exists: {}",
                destination.display()
            ),
        ));
    }
    let output_parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !output_parent.is_dir() {
        return Err((
            EXIT_FAILED_PREFLIGHT,
            "output parent directory must already exist".to_string(),
        ));
    }
    let analysis = app
        .analyze(&path)
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    let resolver = match dependency_plugin {
        Some(plugin_id) => Some(
            dynamic_dependency_resolver(plugin_id)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?,
        ),
        None => None,
    };
    let plan = match resolver.as_ref() {
        Some(resolver) => app.create_plan_with_dependency_resolver(&path, &spec, resolver),
        None => app.create_plan(&path, &spec),
    }
    .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    Ok(PreparedPlan {
        analysis: analysis.data,
        spec,
        destination,
        plan,
    })
}

fn run_plan(
    app: &UniversalApplication,
    path: Option<PathBuf>,
    spec_path: Option<PathBuf>,
    output: Option<PathBuf>,
    json: bool,
    dependency_plugin: Option<&str>,
) -> Result<(), (i32, String)> {
    let prepared = prepare_plan(app, path, spec_path, output, dependency_plugin, true)?;
    let data = serde_json::json!({
        "ok": prepared.plan.ok,
        "status": prepared.plan.status,
        "schema_version": prepared.plan.data.schema_version,
        "source": prepared.analysis,
        "spec": prepared.spec,
        "output": prepared.destination,
        "plan": prepared.plan.data
    });
    if json {
        print_json(&data);
    } else {
        println!("Plan status: {}", data["plan"]["status"]);
        println!("Plan ID: {}", data["plan"]["plan_id"]);
        println!("Output: {}", prepared.destination.display());
        println!("Compatibility: {}", data["plan"]["compatibility"]);
        if let Some(mappings) = data["plan"]["dependency_mappings"].as_array() {
            for mapping in mappings {
                println!(
                    "Dependency {} ({} -> {}): {} [{}]",
                    mapping["source"].as_str().unwrap_or("-"),
                    mapping["source_ecosystem"].as_str().unwrap_or("-"),
                    mapping["target_ecosystem"].as_str().unwrap_or("-"),
                    mapping["target"].as_str().unwrap_or("-"),
                    mapping["status"].as_str().unwrap_or("-")
                );
            }
        }
        if prepared.spec.mode == "convert" {
            println!("Warning: Only the supported TypeScript DTO subset is lowered.");
        } else {
            println!("Warning: Existing source logic is not translated by scaffold mode.");
        }
    }
    Ok(())
}

fn run_preview(
    app: &UniversalApplication,
    path: Option<PathBuf>,
    spec_path: Option<PathBuf>,
    output: Option<PathBuf>,
    json: bool,
    dependency_plugin: Option<&str>,
) -> Result<(), (i32, String)> {
    let prepared = prepare_plan(app, path, spec_path, output, dependency_plugin, false)?;
    let destination_exists = prepared.destination.exists();
    let value = preview_value(&prepared, destination_exists);
    if json {
        print_json(&value);
        return Ok(());
    }
    println!("Conversion preview (read-only; no files are written)");
    println!("Plan ID: {}", value["plan_id"].as_str().unwrap_or("-"));
    println!(
        "Compatibility: {}",
        value["compatibility"].as_str().unwrap_or("-")
    );
    println!(
        "Output: {} ({})",
        prepared.destination.display(),
        if destination_exists {
            "already exists; conversion would refuse"
        } else {
            "new directory"
        }
    );
    println!("IR nodes: {}", value["ir_node_count"]);
    println!("Operations:");
    for operation in value["operations"].as_array().into_iter().flatten() {
        println!(
            "  - {} {} [{}]",
            operation["kind"].as_str().unwrap_or("-"),
            operation["scope"].as_str().unwrap_or("-"),
            operation["approval"].as_str().unwrap_or("-")
        );
    }
    let diagnostics = value["diagnostics"].as_array().cloned().unwrap_or_default();
    if diagnostics.is_empty() {
        println!("Diagnostics: none");
    } else {
        println!("Diagnostics:");
        for diagnostic in diagnostics {
            println!(
                "  - {}: {}",
                diagnostic["code"].as_str().unwrap_or("-"),
                diagnostic["message"].as_str().unwrap_or("-")
            );
        }
    }
    let mappings = value["dependency_mappings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if !mappings.is_empty() {
        println!("Dependency mappings:");
        for mapping in mappings {
            println!(
                "  - {} ({} -> {}): {} [{}]",
                mapping["source"].as_str().unwrap_or("-"),
                mapping["source_ecosystem"].as_str().unwrap_or("-"),
                mapping["target_ecosystem"].as_str().unwrap_or("-"),
                mapping["target"].as_str().unwrap_or("-"),
                mapping["status"].as_str().unwrap_or("-")
            );
        }
    }
    for feature in value["unsupported_features"]
        .as_array()
        .into_iter()
        .flatten()
    {
        println!("Unsupported: {}", feature.as_str().unwrap_or("-"));
    }
    Ok(())
}

fn preview_value(prepared: &PreparedPlan, destination_exists: bool) -> serde_json::Value {
    serde_json::json!({
        "ok": true,
        "status": "previewed",
        "schema_version": 1,
        "source_root": prepared.analysis.root,
        "spec": prepared.spec,
        "output": prepared.destination,
        "output_exists": destination_exists,
        "plan_id": prepared.plan.data.plan_id,
        "compatibility": prepared.plan.data.compatibility,
        "operations": prepared.plan.data.operations,
        "diagnostics": prepared.plan.data.diagnostics,
        "dependency_mappings": prepared.plan.data.dependency_mappings,
        "unsupported_features": prepared.plan.data.ir.unsupported_features,
        "ir_node_count": prepared.plan.data.ir.nodes.len(),
        "cache_status": prepared.plan.data.cache_status
    })
}

fn run_convert(app: &UniversalApplication, options: ConvertOptions) -> Result<(), (i32, String)> {
    let ConvertOptions {
        path,
        spec: spec_path,
        output,
        json,
        frontend_plugin,
        dependency_plugin,
        validator_plugin,
        source_language,
        targets,
        source,
    } = options;
    if frontend_plugin.is_some() && source_language.is_some() {
        return Err((
            EXIT_INVALID_ARGUMENT,
            "--source-language and --frontend-plugin both select the source frontend; use only one"
                .to_string(),
        ));
    }
    if !targets.is_empty() {
        if spec_path.is_some() {
            return Err((
                EXIT_INVALID_ARGUMENT,
                "--target cannot be combined with --spec; use one conversion request form"
                    .to_string(),
            ));
        }
        if frontend_plugin.is_some()
            || dependency_plugin.is_some()
            || validator_plugin.is_some()
            || source_language.is_some()
        {
            return Err((
                EXIT_INVALID_ARGUMENT,
                "--target shorthand does not accept plugin or --source-language options yet; use --spec"
                    .to_string(),
            ));
        }
        let base = resolve_path(path);
        let mut outputs = Vec::new();
        for name in &targets {
            outputs.push(
                output_spec_for_target_name(name)
                    .map_err(|error| (EXIT_INVALID_ARGUMENT, error))?,
            );
        }
        let mut seen_ids = std::collections::BTreeSet::new();
        let mut seen_dirs = std::collections::BTreeSet::new();
        for output_spec in &outputs {
            if !seen_ids.insert(output_spec.id.clone())
                || !seen_dirs.insert(output_spec.directory.clone())
            {
                return Err((
                    EXIT_INVALID_ARGUMENT,
                    format!(
                        "duplicate target output `{}` in --target selection",
                        output_spec.id
                    ),
                ));
            }
        }
        let project_name = base
            .parent()
            .and_then(|parent| parent.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "converted-project".to_string());
        let sources = match source.as_deref().map(str::trim) {
            None | Some("" | "all" | "all-supported") => {
                universal_config::SourceSelectionSpec::default()
            }
            Some(text) => universal_config::SourceSelectionSpec {
                selection: universal_config::SourceSelectionKind::Languages,
                languages: split_csv(Some(text)),
                components: Vec::new(),
                unsupported_policy: universal_config::UnsupportedSourcePolicy::Fail,
            },
        };
        let conversion_spec = universal_config::ConversionSpec {
            schema_version: 2,
            project_name,
            mode: "convert".to_string(),
            sources,
            conversion: universal_config::ConversionSettings {
                mode: universal_config::ConversionMode::Fanout,
                publication: universal_config::PublicationPolicy::Atomic,
            },
            outputs,
            output_strategy: "new-directory".to_string(),
            legacy_targets: BTreeMap::new(),
        };
        let destination = output.unwrap_or_else(|| default_scaffold_output(&base));
        if destination.exists() {
            return Err((
                EXIT_OUTPUT_CONFLICT,
                format!(
                    "output destination already exists: {}",
                    destination.display()
                ),
            ));
        }
        let result = app
            .convert_module_for_conversion_spec(&base, &conversion_spec, &destination)
            .map_err(|error| match error {
                universal_application::ApplicationError::UnsafeOutput(_) => {
                    (EXIT_OUTPUT_CONFLICT, error.to_string())
                }
                universal_application::ApplicationError::Unsupported(_) => {
                    (EXIT_UNSUPPORTED, error.to_string())
                }
                universal_application::ApplicationError::Project(_) => {
                    (EXIT_FAILED_PREFLIGHT, error.to_string())
                }
                _ => (EXIT_INTERNAL_ERROR, error.to_string()),
            })?;
        if json {
            print_json(&result);
        } else {
            println!(
                "Multi-output conversion generated: {}",
                result.data.destination
            );
            println!(
                "  Targets: {} | IR cache: {} | Output cache: {}",
                result.data.target, result.data.ir_cache_status, result.data.output_cache_status
            );
            for file in &result.data.files {
                println!("  - {file}");
            }
        }
        return Ok(());
    }
    let spec_path = spec_path.ok_or((EXIT_INVALID_ARGUMENT, "--spec is required".to_string()))?;
    let spec_text = std::fs::read_to_string(&spec_path)
        .map_err(|error| (EXIT_INVALID_ARGUMENT, error.to_string()))?;
    let conversion_spec =
        parse_spec(&spec_text).map_err(|error| (EXIT_INVALID_ARGUMENT, error.to_string()))?;
    let spec = if conversion_spec.schema_version == 2 {
        // Version-2 documents are consumed natively; do not send them through
        // the version-1 reader. Synthesize the additive legacy view for the
        // shared destination and mode checks below.
        universal_core::ArchitectureSpec {
            schema_version: conversion_spec.schema_version,
            project_name: conversion_spec.project_name.clone(),
            mode: conversion_spec.mode.clone(),
            output_strategy: conversion_spec.output_strategy.clone(),
            targets: BTreeMap::new(),
        }
    } else {
        read_spec(&spec_path).map_err(|error| (EXIT_INVALID_ARGUMENT, error.to_string()))?
    };
    if source_language.is_some()
        && (spec.mode != "convert" || !universal_application::is_module_spec(&spec))
    {
        return Err((
            EXIT_INVALID_ARGUMENT,
            "--source-language selects the frontend for module conversion; this spec has no module target"
                .to_string(),
        ));
    }
    let base = resolve_path(path);
    if spec.output_strategy == "separate-destination" && output.is_none() {
        return Err((
            EXIT_INVALID_ARGUMENT,
            "--output is required when output.strategy is separate-destination".to_string(),
        ));
    }
    let destination = output.unwrap_or_else(|| default_scaffold_output(&base));
    if spec.mode == "convert" {
        if conversion_spec.schema_version == 2 {
            if destination.exists() {
                return Err((
                    EXIT_OUTPUT_CONFLICT,
                    format!(
                        "output destination already exists: {}",
                        destination.display()
                    ),
                ));
            }
            let result = app
                .convert_module_for_conversion_spec(&base, &conversion_spec, &destination)
                .map_err(|error| match error {
                    universal_application::ApplicationError::UnsafeOutput(_) => {
                        (EXIT_OUTPUT_CONFLICT, error.to_string())
                    }
                    universal_application::ApplicationError::Unsupported(_) => {
                        (EXIT_UNSUPPORTED, error.to_string())
                    }
                    universal_application::ApplicationError::Project(_) => {
                        (EXIT_FAILED_PREFLIGHT, error.to_string())
                    }
                    _ => (EXIT_INTERNAL_ERROR, error.to_string()),
                })?;
            if json {
                print_json(&result);
            } else {
                println!(
                    "Multi-output conversion generated: {}",
                    result.data.destination
                );
                println!(
                    "  Targets: {} | IR cache: {} | Output cache: {}",
                    result.data.target,
                    result.data.ir_cache_status,
                    result.data.output_cache_status
                );
                for file in &result.data.files {
                    println!("  - {file}");
                }
            }
            return Ok(());
        }
        if universal_application::is_module_spec(&spec) {
            let map_error = |error: universal_application::ApplicationError| match error {
                universal_application::ApplicationError::UnsafeOutput(_) => {
                    (EXIT_OUTPUT_CONFLICT, error.to_string())
                }
                universal_application::ApplicationError::Unsupported(_) => {
                    (EXIT_UNSUPPORTED, error.to_string())
                }
                // Source input that cannot be read or is over an input bound
                // is a preflight refusal, not an internal failure.
                universal_application::ApplicationError::Project(_) => {
                    (EXIT_FAILED_PREFLIGHT, error.to_string())
                }
                _ => (EXIT_INTERNAL_ERROR, error.to_string()),
            };
            if source_language.is_some() && external_module_plugin_id(&spec).is_some() {
                return Err((
                    EXIT_INVALID_ARGUMENT,
                    "--source-language cannot be combined with an external module backend target"
                        .to_string(),
                ));
            }
            let frontend: Option<Box<dyn universal_application::ExternalFrontend>> =
                match frontend_plugin {
                    Some(plugin_id) => Some(Box::new(
                        dynamic_frontend(&plugin_id)
                            .map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?,
                    )),
                    None => source_language.map(|language| {
                        Box::new(SourceLanguageFrontend::new(language))
                            as Box<dyn universal_application::ExternalFrontend>
                    }),
                };
            let resolver = match dependency_plugin {
                Some(plugin_id) => Some(
                    dynamic_dependency_resolver(&plugin_id)
                        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?,
                ),
                None => None,
            };
            let validator = match validator_plugin {
                Some(plugin_id) => Some(
                    dynamic_validator(&plugin_id)
                        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?,
                ),
                None => None,
            };
            let backend = if frontend.is_none() {
                match external_module_plugin_id(&spec) {
                    Some(plugin_id) => Some(
                        dynamic_backend(&plugin_id)
                            .map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?,
                    ),
                    None => None,
                }
            } else {
                None
            };
            let result = if frontend.is_some()
                || resolver.is_some()
                || validator.is_some()
                || backend.is_some()
            {
                let plugins = universal_application::ModulePluginSet {
                    frontend: frontend.as_deref(),
                    backend: backend
                        .as_ref()
                        .map(|backend| backend as &dyn universal_application::ExternalBackend),
                    dependency_resolver: resolver.as_ref().map(|resolver| {
                        resolver as &dyn universal_application::ExternalDependencyResolver
                    }),
                    validator: validator.as_ref().map(|validator| {
                        validator as &dyn universal_application::ExternalValidator
                    }),
                    bundle_identity: universal_application::PluginBundleIdentity {
                        dependency_resolver: resolver
                            .as_ref()
                            .map(|resolver| resolver.bundle_digest.as_str()),
                        validator: validator
                            .as_ref()
                            .map(|validator| validator.bundle_digest.as_str()),
                    },
                };
                app.convert_typescript_module_for_spec_with_plugins(
                    &base,
                    &spec,
                    &destination,
                    plugins,
                )
                .map_err(map_error)?
            } else {
                app.convert_typescript_module_for_spec(&base, &spec, &destination)
                    .map_err(map_error)?
            };
            if json {
                print_json(&result);
            } else {
                println!(
                    "TypeScript module conversion to {} generated: {}",
                    result.data.target, result.data.destination
                );
                println!(
                    "  IR cache: {} | Output cache: {}",
                    result.data.ir_cache_status, result.data.output_cache_status
                );
                for decision in &result.data.output_cache_files {
                    println!("    {decision}");
                }
                for file in &result.data.files {
                    println!("  - {file}");
                }
            }
            return Ok(());
        }
        if dependency_plugin.is_some() || validator_plugin.is_some() {
            return Err((
                EXIT_INVALID_ARGUMENT,
                "--dependency-plugin and --validator-plugin are dispatched by module conversion; this DTO conversion has no dependency plan or validator stage to report".to_string(),
            ));
        }
        let result = app
            .convert_typescript_dtos_for_spec(&base, &spec, &destination)
            .map_err(|error| match error {
                universal_application::ApplicationError::UnsafeOutput(_) => {
                    (EXIT_OUTPUT_CONFLICT, error.to_string())
                }
                universal_application::ApplicationError::Unsupported(_) => {
                    (EXIT_UNSUPPORTED, error.to_string())
                }
                universal_application::ApplicationError::Project(_) => {
                    (EXIT_FAILED_PREFLIGHT, error.to_string())
                }
                _ => (EXIT_INTERNAL_ERROR, error.to_string()),
            })?;
        if json {
            print_json(&result);
        } else {
            println!(
                "TypeScript DTO conversion to {} generated: {}",
                result.data.target, result.data.destination
            );
            for file in &result.data.files {
                println!("  - {file}");
            }
        }
        return Ok(());
    }
    let result = app
        .scaffold(&spec, &destination)
        .map_err(|error| match error {
            universal_application::ApplicationError::UnsafeOutput(_) => {
                (EXIT_OUTPUT_CONFLICT, error.to_string())
            }
            universal_application::ApplicationError::Unsupported(_) => {
                (EXIT_UNSUPPORTED, error.to_string())
            }
            _ => (EXIT_INTERNAL_ERROR, error.to_string()),
        })?;
    if json {
        print_json(&result);
    } else {
        println!("Scaffold generated: {}", result.data.destination);
        println!("Files:");
        for file in &result.data.files {
            println!("  - {file}");
        }
        println!("Status: {} (no build was run)", result.data.build_status);
    }
    Ok(())
}

fn run_watch(
    app: &UniversalApplication,
    path: Option<PathBuf>,
    spec_path: Option<PathBuf>,
    json: bool,
    once: bool,
) -> Result<(), (i32, String)> {
    let path = resolve_path(path);
    let spec_path = spec_path.ok_or((
        EXIT_INVALID_ARGUMENT,
        "--spec is required for watch mode".to_string(),
    ))?;
    let spec = read_spec(&spec_path).map_err(|error| (EXIT_INVALID_ARGUMENT, error.to_string()))?;
    app.validate_supported_spec(&spec)
        .map_err(|error| (EXIT_UNSUPPORTED, error.to_string()))?;
    let mut last_fingerprint: Option<String> = None;
    loop {
        let fingerprint =
            file_fingerprint(&path).map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
        if last_fingerprint.as_deref() != Some(fingerprint.as_str()) {
            let plan = app
                .create_plan(&path, &spec)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            if json {
                print_json(&serde_json::json!({
                    "ok": true,
                    "status": "planned",
                    "schema_version": 1,
                    "source_fingerprint": fingerprint,
                    "plan": plan.data
                }));
            } else {
                println!(
                    "Change detected; plan {} ({})",
                    plan.data.plan_id, plan.data.compatibility
                );
            }
            last_fingerprint = Some(fingerprint);
        }
        if once {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

struct ToolCommandSpec<'a> {
    program: &'a str,
    arguments: Vec<String>,
    working_directory: &'a Path,
    timeout: Duration,
    max_output_bytes: usize,
}

struct ToolCommandOutcome {
    executable: PathBuf,
    exit_code: Option<i32>,
    success: bool,
    timed_out: bool,
    duration: Duration,
    stdout: String,
    stderr: String,
    stdout_truncated: bool,
    stderr_truncated: bool,
}

#[derive(Debug)]
enum ToolCommandError {
    Missing,
    Failed(String),
}

fn unique_nonce() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

fn read_capped(mut reader: impl Read, limit: usize) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                if kept.len() < limit {
                    let take = count.min(limit - kept.len());
                    kept.extend_from_slice(&buffer[..take]);
                    if take < count {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    (kept, truncated)
}

fn apply_execution_environment(
    command: &mut std::process::Command,
    executable: &Path,
    temporary: &Path,
    program: &str,
) {
    command.env_clear();
    let mut environment = BTreeMap::<String, std::ffi::OsString>::new();
    // Toolchain-relevant variables are passed through explicitly. Everything
    // else (NODE_OPTIONS, PYTHONPATH, RUSTFLAGS, RUSTC_WRAPPER, ...) is dropped.
    for key in [
        "SYSTEMROOT",
        "WINDIR",
        "SystemDrive",
        "HOME",
        "USERPROFILE",
        "RUSTUP_HOME",
        "CARGO_HOME",
        "JAVA_HOME",
        "GOROOT",
        "DOTNET_ROOT",
        "SDKROOT",
        "DEVELOPER_DIR",
        "FLUTTER_ROOT",
    ] {
        if let Some(value) = std::env::var_os(key) {
            environment.insert(key.to_string(), value);
        }
    }
    environment.insert("TEMP".to_string(), temporary.as_os_str().to_os_string());
    environment.insert("TMP".to_string(), temporary.as_os_str().to_os_string());
    let mut path_entries = vec![executable
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()];
    #[cfg(windows)]
    if let Some(system_root) = std::env::var_os("SYSTEMROOT") {
        let system_root = PathBuf::from(system_root);
        path_entries.push(system_root.join("System32"));
        path_entries.push(system_root);
    }
    #[cfg(not(windows))]
    {
        path_entries.push(PathBuf::from("/usr/bin"));
        path_entries.push(PathBuf::from("/bin"));
    }
    environment.insert(
        "PATH".to_string(),
        std::env::join_paths(path_entries).unwrap_or_default(),
    );
    environment.insert("LANG".to_string(), "C.UTF-8".into());
    environment.insert("LC_ALL".to_string(), "C.UTF-8".into());
    match program {
        "python" => {
            environment.insert("PYTHONDONTWRITEBYTECODE".to_string(), "1".into());
            environment.insert("PYTHONHASHSEED".to_string(), "0".into());
        }
        "go" => {
            // Never let the Go toolchain fetch a toolchain or modules.
            environment.insert("GOTOOLCHAIN".to_string(), "local".into());
            environment.insert("GOPROXY".to_string(), "off".into());
            environment.insert("GOFLAGS".to_string(), "".into());
            environment.insert(
                "GOCACHE".to_string(),
                temporary.join("go-cache").into_os_string(),
            );
            environment.insert(
                "GOPATH".to_string(),
                temporary.join("go-path").into_os_string(),
            );
        }
        _ => {}
    }
    command.envs(environment);
}

fn run_tool_command(spec: &ToolCommandSpec<'_>) -> Result<ToolCommandOutcome, ToolCommandError> {
    let executable = resolve_executable(spec.program).ok_or(ToolCommandError::Missing)?;
    let started = Instant::now();
    let temporary = std::env::temp_dir().join(format!(
        ".universal-tool-{}-{}",
        std::process::id(),
        unique_nonce()
    ));
    std::fs::create_dir_all(&temporary).map_err(|error| {
        ToolCommandError::Failed(format!(
            "could not create the temporary execution directory: {error}"
        ))
    })?;
    let mut command = std::process::Command::new(&executable);
    command
        .args(&spec.arguments)
        .current_dir(spec.working_directory)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    apply_execution_environment(&mut command, &executable, &temporary, spec.program);
    let isolate_group = should_isolate_process_group();
    #[cfg(unix)]
    if isolate_group {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&temporary);
            return Err(ToolCommandError::Failed(error.to_string()));
        }
    };
    let captured = match capture_process(
        child,
        spec.timeout,
        spec.max_output_bytes,
        started,
        isolate_group,
    ) {
        Ok(captured) => captured,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&temporary);
            return Err(ToolCommandError::Failed(error.to_string()));
        }
    };
    let _ = std::fs::remove_dir_all(&temporary);
    let exit_code = captured.status.as_ref().and_then(|status| status.code());
    let success = captured
        .status
        .as_ref()
        .is_some_and(|status| status.success());
    Ok(ToolCommandOutcome {
        executable,
        exit_code,
        success,
        timed_out: captured.timed_out,
        duration: started.elapsed(),
        stdout: String::from_utf8_lossy(&captured.stdout).trim().to_string(),
        stderr: String::from_utf8_lossy(&captured.stderr).trim().to_string(),
        stdout_truncated: captured.stdout_truncated,
        stderr_truncated: captured.stderr_truncated,
    })
}

struct CapturedProcess {
    status: Option<std::process::ExitStatus>,
    timed_out: bool,
    stdout: Vec<u8>,
    stdout_truncated: bool,
    stderr: Vec<u8>,
    stderr_truncated: bool,
}

/// On Unix, isolate the child into its own process group only for
/// non-interactive runs. Interactive runs stay in the terminal's foreground
/// group so Ctrl-C reaches the child; isolated runs can be killed as a group on
/// timeout. Windows always uses `taskkill /T` for tree termination.
#[cfg(unix)]
fn should_isolate_process_group() -> bool {
    !std::io::stdin().is_terminal()
}

#[cfg(windows)]
fn should_isolate_process_group() -> bool {
    false
}

fn capture_process(
    mut child: std::process::Child,
    timeout: Duration,
    max_output_bytes: usize,
    started: Instant,
    isolate_group: bool,
) -> io::Result<CapturedProcess> {
    let stdout_thread = child
        .stdout
        .take()
        .map(|stdout| std::thread::spawn(move || read_capped(stdout, max_output_bytes)));
    let stderr_thread = child
        .stderr
        .take()
        .map(|stderr| std::thread::spawn(move || read_capped(stderr, max_output_bytes)));
    let deadline = started + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
        if Instant::now() >= deadline {
            timed_out = true;
            terminate_process_tree(&mut child, isolate_group);
            break None;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let (stdout, stdout_truncated) = stdout_thread
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    let (stderr, stderr_truncated) = stderr_thread
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    Ok(CapturedProcess {
        status,
        timed_out,
        stdout,
        stdout_truncated,
        stderr,
        stderr_truncated,
    })
}

fn run_captured_command(
    mut command: std::process::Command,
    timeout: Duration,
    max_output_bytes: usize,
) -> io::Result<CapturedProcess> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let isolate_group = should_isolate_process_group();
    #[cfg(unix)]
    if isolate_group {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let started = Instant::now();
    let child = command.spawn()?;
    capture_process(child, timeout, max_output_bytes, started, isolate_group)
}

fn terminate_process_tree(child: &mut std::process::Child, isolate_group: bool) {
    let process_id = child.id();
    #[cfg(not(unix))]
    let _ = isolate_group;
    #[cfg(windows)]
    {
        // taskkill is a fixed Windows system utility invoked with a structured
        // argument vector; no shell is involved. It is only used on timeout.
        if let Some(system_root) = std::env::var_os("SYSTEMROOT") {
            let taskkill = PathBuf::from(system_root)
                .join("System32")
                .join("taskkill.exe");
            if taskkill.is_file() {
                let _ = std::process::Command::new(taskkill)
                    .args(["/PID", &process_id.to_string(), "/T", "/F"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
    }
    #[cfg(unix)]
    if isolate_group {
        terminate_process_group(process_id);
    }
    let _ = child.kill();
    let _ = child.wait();
}

// Audited FFI: the child is spawned as its own process group (see
// `CommandExt::process_group`), so a negative PID targets only that group.
#[allow(unsafe_code)]
#[cfg(unix)]
fn terminate_process_group(process_id: u32) {
    if process_id == 0 || process_id > i32::MAX as u32 {
        return;
    }
    unsafe extern "C" {
        fn kill(process_id: i32, signal: i32) -> i32;
    }
    const SIGKILL: i32 = 9;
    unsafe {
        kill(-(process_id as i32), SIGKILL);
    }
}

fn parse_rustc_json_diagnostics(stderr: &str) -> Vec<serde_json::Value> {
    let mut diagnostics = Vec::new();
    for line in stderr.lines() {
        if diagnostics.len() >= MAX_TOOL_DIAGNOSTICS {
            break;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
            continue;
        };
        let message = if value.get("reason").is_some() {
            // cargo --message-format=json wraps rustc diagnostics.
            if value["reason"] != "compiler-message" {
                continue;
            }
            &value["message"]
        } else {
            &value
        };
        if message.get("level").is_none() {
            continue;
        }
        let spans = message
            .get("spans")
            .and_then(serde_json::Value::as_array)
            .map(|spans| {
                spans
                    .iter()
                    .take(8)
                    .map(|span| {
                        serde_json::json!({
                            "file_name":span["file_name"],
                            "line_start":span["line_start"],
                            "column_start":span["column_start"],
                            "line_end":span["line_end"],
                            "column_end":span["column_end"],
                            "is_primary":span["is_primary"]
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        diagnostics.push(serde_json::json!({
            "level": message["level"],
            "code": message.get("code").and_then(|code| code.get("code")).cloned().unwrap_or(serde_json::Value::Null),
            "message": message["message"].as_str().unwrap_or("").chars().take(512).collect::<String>(),
            "spans": spans
        }));
    }
    diagnostics
}

fn parse_tsc_diagnostics(stderr: &str) -> Vec<serde_json::Value> {
    let mut diagnostics = Vec::new();
    for line in stderr.lines() {
        if diagnostics.len() >= MAX_TOOL_DIAGNOSTICS {
            break;
        }
        let Some((location, rest)) = line.split_once("): ") else {
            continue;
        };
        let Some((file_name, coordinates)) = location.rsplit_once('(') else {
            continue;
        };
        let Some((line_start, column_start)) = coordinates.split_once(',') else {
            continue;
        };
        let Some((severity, message)) = rest.split_once(": ") else {
            continue;
        };
        diagnostics.push(serde_json::json!({
            "file_name": file_name,
            "line_start": line_start.parse::<u64>().ok(),
            "column_start": column_start.parse::<u64>().ok(),
            "severity": severity,
            "message": message.chars().take(512).collect::<String>()
        }));
    }
    diagnostics
}

fn parse_python_ast_diagnostics(stderr: &str) -> Vec<serde_json::Value> {
    let mut diagnostics = Vec::new();
    let mut location: Option<(String, Option<u64>)> = None;
    for line in stderr.lines() {
        if diagnostics.len() >= MAX_TOOL_DIAGNOSTICS {
            break;
        }
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("File \"") {
            if let Some((file_name, tail)) = rest.split_once('"') {
                let line_start = tail
                    .split_once("line ")
                    .and_then(|(_, number)| number.split(',').next())
                    .and_then(|number| number.trim().parse::<u64>().ok());
                location = Some((file_name.to_string(), line_start));
            }
        } else if let Some((kind, message)) = trimmed.split_once(": ") {
            if matches!(kind, "SyntaxError" | "IndentationError" | "TabError") {
                diagnostics.push(serde_json::json!({
                    "file_name": location.as_ref().map(|(file_name, _)| file_name.clone()),
                    "line_start": location.as_ref().and_then(|(_, line_start)| *line_start),
                    "severity": "error",
                    "code": kind,
                    "message": message.chars().take(512).collect::<String>()
                }));
            }
        }
    }
    diagnostics
}

fn parse_go_diagnostics(stderr: &str) -> Vec<serde_json::Value> {
    let mut diagnostics = Vec::new();
    for line in stderr.lines() {
        if diagnostics.len() >= MAX_TOOL_DIAGNOSTICS {
            break;
        }
        let trimmed = line.trim();
        let (drive_prefix, rest) = if trimmed.len() > 2 && trimmed.as_bytes()[1] == b':' {
            trimmed.split_at(2)
        } else {
            ("", trimmed)
        };
        let mut parts = rest.splitn(4, ':');
        let (Some(file), Some(line_start), Some(column_start), Some(message)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Ok(line_start), Ok(column_start)) =
            (line_start.parse::<u64>(), column_start.parse::<u64>())
        else {
            continue;
        };
        if file.is_empty() || message.trim().is_empty() {
            continue;
        }
        diagnostics.push(serde_json::json!({
            "file_name": format!("{drive_prefix}{file}"),
            "line_start": line_start,
            "column_start": column_start,
            "severity": "error",
            "message": message.trim().chars().take(512).collect::<String>()
        }));
    }
    diagnostics
}

fn tool_diagnostics(name: &str, stderr: &str) -> serde_json::Value {
    let (format, items) = match name {
        "rustc" => ("rustc-json", parse_rustc_json_diagnostics(stderr)),
        "tsc" => ("tsc-text", parse_tsc_diagnostics(stderr)),
        "python" => ("python-ast", parse_python_ast_diagnostics(stderr)),
        "go" => ("go-text", parse_go_diagnostics(stderr)),
        _ => ("none", Vec::new()),
    };
    serde_json::json!({"format":format,"items":items})
}

fn tool_command_record(
    name: &str,
    arguments: &[String],
    working_directory: &Path,
    outcome: &ToolCommandOutcome,
) -> serde_json::Value {
    serde_json::json!({
        "name":name,
        "args":arguments,
        "executable":outcome.executable.to_string_lossy(),
        "working_directory":working_directory.to_string_lossy(),
        "exit_code":outcome.exit_code,
        "success":outcome.success,
        "timed_out":outcome.timed_out,
        "duration_ms":outcome.duration.as_millis() as u64,
        "stdout":outcome.stdout,
        "stderr":outcome.stderr,
        "stdout_truncated":outcome.stdout_truncated,
        "stderr_truncated":outcome.stderr_truncated,
        "diagnostics":tool_diagnostics(name, &outcome.stderr)
    })
}

fn missing_tool_record(
    name: &str,
    arguments: &[String],
    working_directory: &Path,
) -> serde_json::Value {
    serde_json::json!({
        "name":name,
        "args":arguments,
        "executable":null,
        "working_directory":working_directory.to_string_lossy(),
        "exit_code":null,
        "success":false,
        "timed_out":false,
        "error":"executable was not found on PATH",
        "diagnostics":{"format":"none","items":[]}
    })
}

fn failed_tool_record(
    name: &str,
    arguments: &[String],
    working_directory: &Path,
    error: &str,
) -> serde_json::Value {
    serde_json::json!({
        "name":name,
        "args":arguments,
        "executable":null,
        "working_directory":working_directory.to_string_lossy(),
        "exit_code":null,
        "success":false,
        "timed_out":false,
        "error":error,
        "diagnostics":{"format":"none","items":[]}
    })
}

fn execution_policy_value(
    run: bool,
    allow_execution: bool,
    confirmation: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "policy":"fixed-command",
        "consent":{
            "run":run,
            "allow_execution":allow_execution,
            "confirmation":confirmation
        },
        "exact_executable_path":true,
        "argument_vector":"structured; no shell",
        "working_directory":"the generated target directory",
        "environment":"allowlisted: toolchain variables plus per-invocation TEMP/TMP and a minimal PATH",
        "timeout_ms":TOOL_EXECUTION_TIMEOUT.as_millis() as u64,
        "output_limit_bytes":MAX_TOOL_OUTPUT_BYTES,
        "process_tree_termination":if cfg!(windows) {
            "taskkill /T on timeout, then child kill"
        } else {
            "process group SIGKILL on timeout for non-interactive runs; child kill otherwise"
        },
        "resource_limits":"wall-clock timeout and output size only; CPU and memory quotas are not enforced",
        "diagnostics":"rustc JSON diagnostics are parsed; tsc, Python and Go text diagnostics are parsed where structured"
    })
}

fn run_validate(
    path: &Path,
    json: bool,
    allow_execution: bool,
    run: bool,
    confirmation: Option<&str>,
) -> Result<(), (i32, String)> {
    if run && !allow_execution {
        return Err((
            EXIT_INVALID_ARGUMENT,
            "--allow-execution is required with --run".to_string(),
        ));
    }
    if allow_execution && !run {
        return Err((
            EXIT_INVALID_ARGUMENT,
            "--allow-execution requires --run".to_string(),
        ));
    }
    if !path.exists() {
        return Err((
            EXIT_FAILED_PREFLIGHT,
            "output path does not exist".to_string(),
        ));
    }
    let frontend = path.join("frontend");
    let targets = output_validation_targets(path);
    let frontend_present = frontend.join("package.json").is_file();
    let python_backend_present = targets.python_backend_present;
    let rust_backend_present = !targets.rust_models.is_empty() || !targets.rust_crates.is_empty();
    let go_backend_present = !targets.go_modules.is_empty();
    let backend_present = python_backend_present || rust_backend_present || go_backend_present;
    let node = if frontend_present {
        version_of("node", "--version")
    } else {
        Some("not-required".to_string())
    };
    let npm = if frontend_present {
        version_of("npm", "--version")
    } else {
        Some("not-required".to_string())
    };
    let python = if python_backend_present {
        version_of("python", "--version")
    } else {
        Some("not-required".to_string())
    };
    let mut build_status = "not-run".to_string();
    let test_status = "not-run".to_string();
    let mut commands = Vec::<serde_json::Value>::new();
    if run {
        if confirmation != Some(VALIDATE_CONFIRMATION) {
            return Err((
                EXIT_INVALID_ARGUMENT,
                format!("--confirm {VALIDATE_CONFIRMATION} is required for validation execution"),
            ));
        }
        if frontend_present {
            let arguments = vec![
                "--noEmit".to_string(),
                "-p".to_string(),
                "tsconfig.json".to_string(),
            ];
            let outcome = run_tool_command(&ToolCommandSpec {
                program: "tsc",
                arguments: arguments.clone(),
                working_directory: &frontend,
                timeout: TOOL_EXECUTION_TIMEOUT,
                max_output_bytes: MAX_TOOL_OUTPUT_BYTES,
            });
            match outcome {
                Ok(outcome) => {
                    build_status = merge_build_status(
                        &build_status,
                        if outcome.success { "passed" } else { "failed" },
                    );
                    commands.push(tool_command_record("tsc", &arguments, &frontend, &outcome));
                }
                Err(ToolCommandError::Missing) => {
                    build_status = merge_build_status(&build_status, "toolchain-missing");
                    commands.push(missing_tool_record("tsc", &arguments, &frontend));
                }
                Err(ToolCommandError::Failed(error)) => {
                    build_status = merge_build_status(&build_status, "failed");
                    commands.push(failed_tool_record("tsc", &arguments, &frontend, &error));
                }
            }
        }
        for rust_model in &targets.rust_models {
            validate_rust_source(
                rust_model,
                path,
                "universal_validation",
                "2021",
                &mut build_status,
                &mut commands,
            )?;
        }
        for rust_crate in &targets.rust_crates {
            validate_rust_source(
                &rust_crate.root,
                path,
                &rust_crate.crate_name,
                &rust_crate.edition,
                &mut build_status,
                &mut commands,
            )?;
        }
        if python_backend_present {
            let arguments = vec![
                "-I".to_string(),
                "-B".to_string(),
                "-c".to_string(),
                PYTHON_AST_VALIDATION.to_string(),
                "backend".to_string(),
            ];
            let outcome = run_tool_command(&ToolCommandSpec {
                program: "python",
                arguments: arguments.clone(),
                working_directory: path,
                timeout: TOOL_EXECUTION_TIMEOUT,
                max_output_bytes: MAX_TOOL_OUTPUT_BYTES,
            });
            let recorded_arguments = vec![
                "-I".to_string(),
                "-B".to_string(),
                "-c".to_string(),
                "<fixed-ast-syntax-check>".to_string(),
                "backend".to_string(),
            ];
            match outcome {
                Ok(outcome) => {
                    build_status = merge_build_status(
                        &build_status,
                        if outcome.success { "passed" } else { "failed" },
                    );
                    commands.push(tool_command_record(
                        "python",
                        &recorded_arguments,
                        path,
                        &outcome,
                    ));
                }
                Err(ToolCommandError::Missing) => {
                    build_status = merge_build_status(&build_status, "toolchain-missing");
                    commands.push(missing_tool_record("python", &recorded_arguments, path));
                }
                Err(ToolCommandError::Failed(error)) => {
                    build_status = merge_build_status(&build_status, "failed");
                    commands.push(failed_tool_record(
                        "python",
                        &recorded_arguments,
                        path,
                        &error,
                    ));
                }
            }
        }
        for go_module in &targets.go_modules {
            let arguments = vec!["build".to_string(), "./...".to_string()];
            let outcome = run_tool_command(&ToolCommandSpec {
                program: "go",
                arguments: arguments.clone(),
                working_directory: go_module,
                timeout: TOOL_EXECUTION_TIMEOUT,
                max_output_bytes: MAX_TOOL_OUTPUT_BYTES,
            });
            match outcome {
                Ok(outcome) => {
                    build_status = merge_build_status(
                        &build_status,
                        if outcome.success { "passed" } else { "failed" },
                    );
                    commands.push(tool_command_record("go", &arguments, go_module, &outcome));
                }
                Err(ToolCommandError::Missing) => {
                    build_status = merge_build_status(&build_status, "toolchain-missing");
                    commands.push(missing_tool_record("go", &arguments, go_module));
                }
                Err(ToolCommandError::Failed(error)) => {
                    build_status = merge_build_status(&build_status, "failed");
                    commands.push(failed_tool_record("go", &arguments, go_module, &error));
                }
            }
        }
    }
    let checks_found = !commands.is_empty();
    let validation_error = match build_status.as_str() {
        "failed" => Some((
            EXIT_VALIDATION_FAILURE,
            "one or more confirmed validation commands failed".to_string(),
        )),
        "toolchain-missing" => Some((
            EXIT_TOOLCHAIN_MISSING,
            "a toolchain required for confirmed validation is unavailable".to_string(),
        )),
        _ => None,
    };
    let result = serde_json::json!({
        "ok": validation_error.is_none(),
        "status": if validation_error.is_some() {
            "validation-failed"
        } else if run && checks_found {
            "validated"
        } else {
            "inspected"
        },
        "schema_version": 1,
        "build_status": build_status,
        "test_status": test_status,
        "frontend_present": frontend_present,
        "backend_present": backend_present,
        "rust_backend_present": rust_backend_present,
        "python_backend_present": python_backend_present,
        "go_backend_present": go_backend_present,
        "toolchains": {
            "rust": if rust_backend_present {
                version_of("rustc", "--version")
            } else {
                Some("not-required".to_string())
            },
            "node":node,
            "npm":npm,
            "python":python,
            "go": if go_backend_present {
                version_of("go", "version")
            } else {
                Some("not-required".to_string())
            }
        },
        "commands": commands,
        "execution": execution_policy_value(run, allow_execution, confirmation),
        "message": if run && checks_found {
            "Fixed compile checks were run after explicit confirmation; application tests were not run."
        } else if run {
            "No supported compile target was found under this output directory."
        } else {
            "No build or test command was selected or approved."
        }
    });
    if json {
        print_json(&result);
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&result)
                .unwrap_or_else(|error| { format!("JSON formatting error: {error}") })
        );
    }
    match validation_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// One generated Rust module crate: the manifest plus the library root it
/// declares, compiled with `rustc` without mutating the generated tree.
struct RustCrateTarget {
    root: std::path::PathBuf,
    crate_name: String,
    edition: String,
}

struct OutputValidationTargets {
    python_backend_present: bool,
    rust_models: Vec<std::path::PathBuf>,
    rust_crates: Vec<RustCrateTarget>,
    go_modules: Vec<std::path::PathBuf>,
}

fn output_validation_targets(path: &Path) -> OutputValidationTargets {
    let backend = path.join("backend");
    let shared = path.join("shared");
    let python_backend_present =
        backend.join("pyproject.toml").is_file() || backend.join("models.py").is_file();
    let rust_models = [backend.join("models.rs"), shared.join("models.rs")]
        .into_iter()
        .filter(|model| model.is_file())
        .collect();
    let mut rust_crates = Vec::new();
    let mut go_modules = Vec::new();
    for directory in [&backend, &shared] {
        if directory.join("Cargo.toml").is_file() {
            if let Some(target) = rust_crate_target(directory) {
                rust_crates.push(target);
            }
        }
        if directory.join("go.mod").is_file() {
            go_modules.push(directory.clone());
        }
    }
    OutputValidationTargets {
        python_backend_present,
        rust_models,
        rust_crates,
        go_modules,
    }
}

/// Resolve the library root a generated `Cargo.toml` declares (explicit
/// `[lib] path`, then the module-conversion `lib.rs`, then Cargo's default).
fn rust_crate_target(directory: &Path) -> Option<RustCrateTarget> {
    let manifest_text = std::fs::read_to_string(directory.join("Cargo.toml")).ok()?;
    let manifest = manifest_text.parse::<toml::Value>().ok()?;
    let declared = manifest
        .get("lib")
        .and_then(|library| library.get("path"))
        .and_then(toml::Value::as_str)
        .map(|path| directory.join(path));
    let root = [
        declared,
        Some(directory.join("lib.rs")),
        Some(directory.join("src").join("lib.rs")),
    ]
    .into_iter()
    .flatten()
    .find(|candidate| candidate.is_file())?;
    let package = manifest.get("package");
    let package_name = package
        .and_then(|package| package.get("name"))
        .and_then(toml::Value::as_str)
        .unwrap_or("universal_validation");
    let mut crate_name = package_name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if crate_name.is_empty() {
        crate_name.push_str("universal_validation");
    } else if crate_name
        .chars()
        .next()
        .is_some_and(|character| character.is_ascii_digit())
    {
        crate_name.insert_str(0, "crate_");
    }
    let edition = package
        .and_then(|package| package.get("edition"))
        .and_then(toml::Value::as_str)
        .unwrap_or("2021")
        .to_string();
    Some(RustCrateTarget {
        root,
        crate_name,
        edition,
    })
}

/// Compile one generated Rust source file as a metadata-only library and
/// record the fixed command. Used for DTO model files and module crates.
fn validate_rust_source(
    source: &Path,
    output_root: &Path,
    crate_name: &str,
    edition: &str,
    build_status: &mut String,
    commands: &mut Vec<serde_json::Value>,
) -> Result<(), (i32, String)> {
    let source_name = source.file_name().ok_or_else(|| {
        (
            EXIT_INTERNAL_ERROR,
            format!(
                "Rust validation target has no file name: {}",
                source.display()
            ),
        )
    })?;
    let source_name_display = source_name.to_string_lossy().into_owned();
    let source_target = source
        .strip_prefix(output_root)
        .unwrap_or(source)
        .to_string_lossy()
        .replace('\\', "/");
    let source_directory = source.parent().ok_or_else(|| {
        (
            EXIT_INTERNAL_ERROR,
            format!(
                "Rust validation target has no parent directory: {}",
                source.display()
            ),
        )
    })?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?
        .as_nanos();
    let temporary_output = std::env::temp_dir().join(format!(
        ".universal-rust-validation-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir(&temporary_output)
        .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
    let arguments = vec![
        format!("--edition={edition}"),
        "--crate-type=lib".to_string(),
        "--emit=metadata".to_string(),
        format!("--crate-name={crate_name}"),
        "--error-format=json".to_string(),
        "--out-dir".to_string(),
        temporary_output.to_string_lossy().into_owned(),
        source_name_display.clone(),
    ];
    let outcome = run_tool_command(&ToolCommandSpec {
        program: "rustc",
        arguments,
        working_directory: source_directory,
        timeout: TOOL_EXECUTION_TIMEOUT,
        max_output_bytes: MAX_TOOL_OUTPUT_BYTES,
    });
    let cleanup = std::fs::remove_dir_all(&temporary_output);
    if let Err(error) = cleanup {
        return Err((
            EXIT_INTERNAL_ERROR,
            format!(
                "failed to clean Rust validation output {}: {error}",
                temporary_output.display()
            ),
        ));
    }
    let recorded_arguments = vec![
        format!("--edition={edition}"),
        "--crate-type=lib".to_string(),
        "--emit=metadata".to_string(),
        format!("--crate-name={crate_name}"),
        "--error-format=json".to_string(),
        "--out-dir".to_string(),
        "<temporary-directory>".to_string(),
        source_name_display,
    ];
    match outcome {
        Ok(outcome) => {
            *build_status = merge_build_status(
                build_status,
                if outcome.success { "passed" } else { "failed" },
            );
            let mut record =
                tool_command_record("rustc", &recorded_arguments, source_directory, &outcome);
            record["target"] = serde_json::json!(source_target);
            commands.push(record);
        }
        Err(ToolCommandError::Missing) => {
            *build_status = merge_build_status(build_status, "toolchain-missing");
            let mut record = missing_tool_record("rustc", &recorded_arguments, source_directory);
            record["target"] = serde_json::json!(source_target);
            commands.push(record);
        }
        Err(ToolCommandError::Failed(error)) => {
            *build_status = merge_build_status(build_status, "failed");
            let mut record =
                failed_tool_record("rustc", &recorded_arguments, source_directory, &error);
            record["target"] = serde_json::json!(source_target);
            commands.push(record);
        }
    }
    Ok(())
}

fn merge_build_status(current: &str, next: impl AsRef<str>) -> String {
    let next = next.as_ref();
    if current == "failed" || next == "failed" {
        "failed".to_string()
    } else if current == "toolchain-missing" || next == "toolchain-missing" {
        "toolchain-missing".to_string()
    } else if current == "not-run" {
        next.to_string()
    } else {
        current.to_string()
    }
}

fn run_doctor(json: bool) -> Result<(), (i32, String)> {
    let value = toolchains_value();
    if json {
        print_json(&value);
    } else {
        println!("{}", format_toolchain_report(&value)?);
    }
    Ok(())
}

fn format_toolchain_report(value: &serde_json::Value) -> Result<String, (i32, String)> {
    let toolchains = value
        .get("toolchains")
        .and_then(serde_json::Value::as_object)
        .ok_or((
            EXIT_INTERNAL_ERROR,
            "toolchain report is missing its toolchains object".to_string(),
        ))?;
    let mut lines = vec!["Local toolchain inventory".to_string()];
    for (name, toolchain) in toolchains {
        let status = toolchain
            .get("status")
            .and_then(serde_json::Value::as_str)
            .ok_or((
                EXIT_INTERNAL_ERROR,
                format!("toolchain report is missing the status for {name}"),
            ))?;
        lines.push(format!("{}: {status}", name.replace('_', " ")));

        let commands = toolchain
            .get("commands")
            .and_then(serde_json::Value::as_object)
            .ok_or((
                EXIT_INTERNAL_ERROR,
                format!("toolchain report is missing the commands for {name}"),
            ))?;
        for (command_name, command) in commands {
            let command_status = command
                .get("status")
                .and_then(serde_json::Value::as_str)
                .ok_or((
                    EXIT_INTERNAL_ERROR,
                    format!("toolchain report is missing the status for {name}/{command_name}"),
                ))?;
            let version = command.get("version").and_then(serde_json::Value::as_str);
            match version {
                Some(version) => {
                    lines.push(format!("  {command_name}: {command_status} - {version}"))
                }
                None => lines.push(format!("  {command_name}: {command_status}")),
            }

            if let Some(identity) = command.get("executable_identity") {
                if let Some(path) = identity.get("path").and_then(serde_json::Value::as_str) {
                    lines.push(format!("    executable: {path}"));
                }
                if let Some(sha256) = identity.get("sha256").and_then(serde_json::Value::as_str) {
                    lines.push(format!("    SHA-256: {sha256}"));
                }
                if let Some(diagnostic) = identity
                    .get("diagnostic")
                    .and_then(serde_json::Value::as_str)
                {
                    lines.push(format!("    identity: unavailable - {diagnostic}"));
                }
            }
            if let Some(classification) = command
                .get("classification")
                .and_then(serde_json::Value::as_str)
            {
                lines.push(format!("    classification: {classification}"));
            }
            if command
                .get("binary")
                .and_then(|binary| binary.get("status"))
                .and_then(serde_json::Value::as_str)
                == Some("inspected")
            {
                if let Some(binary) = command.get("binary") {
                    let format = binary
                        .get("format")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("unknown");
                    let architecture = binary
                        .get("architecture")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("unknown");
                    let compatibility = binary
                        .get("platform")
                        .and_then(|platform| platform.get("status"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("unknown");
                    lines.push(format!(
                        "    binary: {format}/{architecture} ({compatibility})"
                    ));
                }
            }
            if command
                .get("provenance")
                .and_then(|provenance| provenance.get("confidence"))
                .and_then(serde_json::Value::as_str)
                != Some("not-determined")
            {
                if let Some(kind) = command
                    .get("provenance")
                    .and_then(|provenance| provenance.get("kind"))
                    .and_then(serde_json::Value::as_str)
                {
                    lines.push(format!("    provenance: {kind} (inferred from path)"));
                }
            }
            if command_status == "detected" {
                if let Some(runtime) = command.get("runtime_sdk") {
                    if let (Some(kind), Some(path)) = (
                        runtime.get("kind").and_then(serde_json::Value::as_str),
                        runtime.get("path").and_then(serde_json::Value::as_str),
                    ) {
                        lines.push(format!("    runtime/SDK: {kind} at {path}"));
                    }
                }
                if let Some(capabilities) = command
                    .get("capabilities")
                    .and_then(serde_json::Value::as_array)
                    .filter(|capabilities| !capabilities.is_empty())
                {
                    let capabilities = capabilities
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ");
                    lines.push(format!("    capabilities: {capabilities}"));
                }
            }
            if let Some(reason) = command.get("reason").and_then(serde_json::Value::as_str) {
                lines.push(format!("    note: {reason}"));
            }
            if let Some(entry_point) = command.get("tool_entry_point") {
                if let Some(path) = entry_point.get("path").and_then(serde_json::Value::as_str) {
                    lines.push(format!("    tool entry point: {path}"));
                }
                if let Some(sha256) = entry_point
                    .get("sha256")
                    .and_then(serde_json::Value::as_str)
                {
                    lines.push(format!("    entry point SHA-256: {sha256}"));
                }
                if let Some(diagnostic) = entry_point
                    .get("diagnostic")
                    .and_then(serde_json::Value::as_str)
                {
                    lines.push(format!(
                        "    entry point identity: unavailable - {diagnostic}"
                    ));
                }
            }
        }
    }
    lines.push(
        "Identity policy: SHA-256 fingerprints identify file contents; publisher signatures are not verified."
            .to_string(),
    );
    lines.push(
        "Installation: unavailable; no trustworthy installer source is configured.".to_string(),
    );
    Ok(lines.join("\n"))
}

fn toolchains_value() -> serde_json::Value {
    let toolchains = toolchain_report();
    serde_json::json!({
        "schema_version": 1,
        "platform": {
            "os": std::env::consts::OS,
            "architecture": std::env::consts::ARCH,
            "family": std::env::consts::FAMILY,
            "executable_suffix": std::env::consts::EXE_SUFFIX
        },
        "fingerprint_policy": {
            "algorithm": "sha256",
            "subject": "executable file contents",
            "publisher_signature": "not-verified",
            "max_bytes": MAX_TOOLCHAIN_IDENTITY_BYTES,
            "note": "A content fingerprint identifies a file; it does not establish who published it."
        },
        "capability_policy": "Capabilities describe what each tool can do. UNIVERSAL invokes only the fixed validation commands documented in docs/TOOLCHAINS.md.",
        "installation": toolchain_installation_status(),
        "rust": toolchains["rust"]["commands"]["rustc"]["version"],
        "node": toolchains["javascript_typescript"]["commands"]["node"]["version"],
        "npm": toolchains["javascript_typescript"]["commands"]["npm"]["version"],
        "python": toolchains["python"]["commands"]["python"]["version"],
        "go": toolchains["go"]["commands"]["go"]["version"],
        "toolchains": toolchains
    })
}

fn toolchain_installation_status() -> serde_json::Value {
    serde_json::json!({
        "status":"unavailable",
        "reason":"No trustworthy installer can be built in this environment: there is no network or package-registry access, and no pinned official release metadata with checksums or signatures is configured or verified.",
        "required_controls":[
            "official source metadata with pinned versions",
            "download checksum and publisher signature verification",
            "archive path-traversal defense and safe extraction",
            "atomic install with rollback and version coexistence",
            "explicit per-toolchain confirmation",
            "user-local install by default, PATH changes only with consent",
            "no arbitrary shell script execution",
            "audit log with provenance"
        ],
        "owner_action":"Provide pinned official release metadata plus checksums/signatures for each toolchain (or approve a trusted package-manager integration), then approve the installer design before implementation."
    })
}

fn probe_toolchain(commands: &[(&str, &str)]) -> serde_json::Value {
    // Bounded concurrency: at most four probes run at once, and results are
    // collected into a BTreeMap so the report order never depends on timing.
    let parallelism = std::thread::available_parallelism()
        .map_or(1, |count| count.get())
        .clamp(1, MAX_TOOLCHAIN_PROBES_IN_FLIGHT);
    let mut probed = BTreeMap::new();
    for chunk in commands.chunks(parallelism) {
        let results = std::thread::scope(|scope| {
            let handles = chunk
                .iter()
                .map(|(name, argument)| {
                    scope.spawn(move || {
                        let name = *name;
                        let report = std::panic::catch_unwind(|| probe_command(name, argument))
                            .unwrap_or_else(|_| {
                                serde_json::json!({
                                    "status":"probe-failed",
                                    "version":null,
                                    "diagnostic":"toolchain probe panicked"
                                })
                            });
                        (name.to_string(), report)
                    })
                })
                .collect::<Vec<_>>();
            handles
                .into_iter()
                .filter_map(|handle| handle.join().ok())
                .collect::<Vec<_>>()
        });
        for (name, mut report) in results {
            enrich_toolchain_command(&name, &mut report);
            probed.insert(name, report);
        }
    }
    let status = if probed
        .values()
        .any(|command| command["status"] == "detected")
    {
        "detected"
    } else if probed
        .values()
        .any(|command| command["status"] == "probe-failed")
    {
        "probe-failed"
    } else if probed
        .values()
        .any(|command| command["status"] == "version-unavailable")
    {
        "version-unavailable"
    } else {
        "not-detected"
    };
    serde_json::json!({"status":status,"commands":probed})
}

fn probe_command(name: &str, argument: &str) -> serde_json::Value {
    if name == "npm" {
        probe_npm_version(argument)
    } else if name == "xcodebuild" {
        probe_xcodebuild(argument)
    } else {
        probe_version(name, argument)
    }
}

fn classify_probe_status(status: &str) -> &'static str {
    match status {
        "detected" => "installed",
        "not-detected" => "not-installed",
        "probe-failed" => "probe-error",
        "version-unavailable" => "installed-version-unknown",
        "platform-unavailable" => "platform-unavailable",
        "not-probed" => "not-probed",
        _ => "unknown",
    }
}

fn enrich_toolchain_command(name: &str, report: &mut serde_json::Value) {
    let Some(object) = report.as_object_mut() else {
        return;
    };
    let status = object
        .get("status")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    object.insert(
        "classification".to_string(),
        serde_json::json!(classify_probe_status(&status)),
    );
    let executable = object
        .get("executable_identity")
        .and_then(|identity| identity.get("path"))
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from);
    object.insert(
        "binary".to_string(),
        executable_binary_details(executable.as_deref()),
    );
    if let Some(entry_point) = object
        .get("tool_entry_point")
        .and_then(|identity| identity.get("path"))
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
    {
        object.insert(
            "tool_entry_point_binary".to_string(),
            executable_binary_details(Some(&entry_point)),
        );
    }
    object.insert(
        "provenance".to_string(),
        executable_provenance(executable.as_deref()),
    );
    object.insert(
        "runtime_sdk".to_string(),
        runtime_sdk(name, executable.as_deref()),
    );
    object.insert(
        "capabilities".to_string(),
        serde_json::json!(toolchain_capabilities(name)),
    );
    object.insert(
        "publisher_signature".to_string(),
        serde_json::json!({
            "status":"not-verified",
            "note":"The SHA-256 fingerprint identifies file contents; it is not a publisher signature."
        }),
    );
}

fn executable_binary_details(executable: Option<&Path>) -> serde_json::Value {
    let Some(executable) = executable else {
        return serde_json::json!({
            "status":"unavailable",
            "format":null,
            "architecture":null,
            "platform":platform_compatibility("unknown", "unknown"),
            "detail":"no executable path was resolved"
        });
    };
    match inspect_executable_format(executable) {
        Ok((format, architecture, detail)) => serde_json::json!({
            "status":"inspected",
            "format":format,
            "architecture":architecture,
            "platform":platform_compatibility(format, architecture),
            "detail":detail
        }),
        Err(error) => serde_json::json!({
            "status":"unavailable",
            "format":null,
            "architecture":null,
            "platform":platform_compatibility("unknown", "unknown"),
            "detail":error.to_string()
        }),
    }
}

fn inspect_executable_format(path: &Path) -> io::Result<(&'static str, &'static str, String)> {
    let mut file = std::fs::File::open(path)?;
    let mut header = [0u8; 64];
    let read = file.read(&mut header)?;
    let header = &header[..read];
    if header.starts_with(b"MZ") {
        if header.len() < 0x40 {
            return Ok(("pe", "unknown", "truncated DOS header".to_string()));
        }
        let offset =
            u32::from_le_bytes([header[0x3c], header[0x3d], header[0x3e], header[0x3f]]) as u64;
        file.seek(SeekFrom::Start(offset))?;
        let mut pe = [0u8; 6];
        file.read_exact(&mut pe)?;
        if &pe[..4] != b"PE\0\0" {
            return Ok((
                "unknown",
                "unknown",
                "MZ header without a PE signature".to_string(),
            ));
        }
        let machine = u16::from_le_bytes([pe[4], pe[5]]);
        let architecture = match machine {
            0x8664 => "x86_64",
            0x014c => "x86",
            0xaa64 => "aarch64",
            0x01c4 => "arm",
            0x0200 => "ia64",
            _ => "unknown",
        };
        return Ok(("pe", architecture, format!("PE machine 0x{machine:04x}")));
    }
    if header.starts_with(b"\x7fELF") {
        if header.len() < 20 {
            return Ok(("elf", "unknown", "truncated ELF header".to_string()));
        }
        let class = match header[4] {
            1 => "ELF32",
            2 => "ELF64",
            _ => "ELF?",
        };
        let little_endian = header[5] == 1;
        let machine = if little_endian {
            u16::from_le_bytes([header[18], header[19]])
        } else {
            u16::from_be_bytes([header[18], header[19]])
        };
        let architecture = match machine {
            0x3e => "x86_64",
            0x03 => "x86",
            0xb7 => "aarch64",
            0x28 => "arm",
            _ => "unknown",
        };
        let endianness = if little_endian {
            "little-endian"
        } else {
            "big-endian"
        };
        return Ok((
            "elf",
            architecture,
            format!("{class} {endianness} machine 0x{machine:04x}"),
        ));
    }
    if header.len() >= 8
        && matches!(
            header[..4],
            [0xfe, 0xed, 0xfa, 0xce]
                | [0xce, 0xfa, 0xed, 0xfe]
                | [0xfe, 0xed, 0xfa, 0xcf]
                | [0xcf, 0xfa, 0xed, 0xfe]
        )
    {
        let little_endian = matches!(
            header[..4],
            [0xce, 0xfa, 0xed, 0xfe] | [0xcf, 0xfa, 0xed, 0xfe]
        );
        let cpu = if little_endian {
            u32::from_le_bytes([header[4], header[5], header[6], header[7]])
        } else {
            u32::from_be_bytes([header[4], header[5], header[6], header[7]])
        };
        let architecture = match cpu {
            7 => "x86",
            0x0100_0007 => "x86_64",
            12 => "arm",
            0x0100_000c => "aarch64",
            _ => "unknown",
        };
        return Ok(("macho", architecture, format!("Mach-O cputype 0x{cpu:08x}")));
    }
    if header.starts_with(&[0xca, 0xfe, 0xba, 0xbe]) {
        return Ok((
            "macho",
            "universal",
            "0xcafebabe container (Mach-O universal binary or Java class)".to_string(),
        ));
    }
    if header.starts_with(b"#!") {
        let interpreter = String::from_utf8_lossy(header)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(160)
            .collect::<String>();
        return Ok(("script", "interpreter", format!("shebang {interpreter}")));
    }
    let leading = header
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ");
    Ok((
        "unknown",
        "unknown",
        format!("unrecognized header {leading}"),
    ))
}

fn platform_compatibility(format: &str, architecture: &str) -> serde_json::Value {
    let host_os = std::env::consts::OS;
    let host_arch = std::env::consts::ARCH;
    let os_compatible = match format {
        "pe" => Some(host_os == "windows"),
        "elf" => Some(matches!(host_os, "linux" | "android" | "freebsd")),
        "macho" => Some(matches!(host_os, "macos" | "ios")),
        _ => None,
    };
    let architecture_compatible = architecture == host_arch || architecture == "universal";
    let status = match format {
        "script" => "interpreter",
        "unknown" => "unknown",
        _ => match os_compatible {
            Some(false) => "incompatible",
            _ if architecture == "unknown" => "unknown",
            _ if architecture_compatible => "native",
            _ => "emulated-or-incompatible",
        },
    };
    serde_json::json!({
        "host_os":host_os,
        "host_arch":host_arch,
        "status":status
    })
}

fn executable_provenance(executable: Option<&Path>) -> serde_json::Value {
    let Some(executable) = executable else {
        return serde_json::json!({
            "kind":"unknown",
            "confidence":"not-determined",
            "evidence":null,
            "note":"No executable path was resolved. Publisher identity is not verified."
        });
    };
    let path = executable
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let (kind, evidence) = if path.contains("/.rustup/toolchains/") {
        ("rustup", ".rustup/toolchains")
    } else if path.contains("/.cargo/bin/") {
        ("cargo-bin", ".cargo/bin")
    } else if path.contains("/nvm/") {
        ("nvm", "nvm")
    } else if path.contains("/fnm/") {
        ("fnm", "fnm")
    } else if path.contains("/volta/") {
        ("volta", "volta")
    } else if path.contains("/scoop/") {
        ("scoop", "scoop")
    } else if path.contains("/chocolatey/") {
        ("chocolatey", "chocolatey")
    } else if path.contains("/winget/") || path.contains("/windowsapps/") {
        ("winget-or-store", "winget/WindowsApps")
    } else if path.contains("/.pyenv/") {
        ("pyenv", ".pyenv")
    } else if path.contains("/anaconda")
        || path.contains("/miniconda")
        || path.contains("/miniforge")
    {
        ("conda", "conda installation")
    } else if path.contains("/opt/homebrew/")
        || path.contains("/usr/local/cellar/")
        || path.contains("/home/linuxbrew/")
    {
        ("homebrew", "Homebrew prefix")
    } else if path.contains("/program files/nodejs/") {
        ("node-official-installer", "Program Files/nodejs")
    } else if path.contains("/.dotnet/") || path.contains("/program files/dotnet/") {
        ("dotnet-install", ".dotnet or Program Files/dotnet")
    } else if path.contains("/go/bin/") || path.contains("/go1.") {
        ("go-distribution", "Go installation directory")
    } else if path.contains("/jdk") || path.contains("/jvm/") || path.contains("/java/") {
        ("jdk-distribution", "JDK installation directory")
    } else if path.contains("/xcode") || path.contains("/developer/") {
        ("apple-xcode", "Xcode/Developer directory")
    } else if path.contains("/python3") || path.contains("/python/") {
        ("python-installation", "Python installation directory")
    } else {
        ("unknown", "no recognized installation-manager marker")
    };
    serde_json::json!({
        "kind":kind,
        "confidence":"inferred-from-executable-path",
        "evidence":evidence,
        "note":"Path-based inference only. Publisher identity and signatures are not verified."
    })
}

fn runtime_sdk(name: &str, executable: Option<&Path>) -> serde_json::Value {
    let environment = |key: &str| {
        std::env::var_os(key).map(|value| PathBuf::from(value).to_string_lossy().into_owned())
    };
    let executable_path = executable.map(|path| path.to_string_lossy().into_owned());
    let entry = |kind: &str, path: Option<String>, source: &str| match path {
        Some(path) => serde_json::json!({"kind":kind,"path":path,"source":source}),
        None => serde_json::Value::Null,
    };
    match name {
        "npm" => entry(
            "node-runtime",
            executable_path,
            "executable of the npm entry point",
        ),
        "node" => entry("node-runtime", executable_path, "self"),
        "python" | "python3" => entry("python-interpreter", executable_path, "self"),
        "go" => {
            let inferred = executable
                .and_then(|path| path.parent())
                .and_then(|bin| bin.parent())
                .map(|root| root.to_string_lossy().into_owned());
            entry(
                "go-sdk",
                environment("GOROOT").or(inferred),
                "GOROOT or inferred from the go executable",
            )
        }
        "java" | "javac" | "gradle" | "kotlinc" => entry(
            "jvm-sdk",
            environment("JAVA_HOME")
                .or_else(|| environment("GRADLE_HOME"))
                .or_else(|| environment("KOTLIN_HOME")),
            "JAVA_HOME/GRADLE_HOME/KOTLIN_HOME",
        ),
        "dotnet" => entry("dotnet-sdk", environment("DOTNET_ROOT"), "DOTNET_ROOT"),
        "swift" | "swiftc" | "xcodebuild" => entry(
            "apple-sdk",
            environment("DEVELOPER_DIR").or_else(|| environment("SDKROOT")),
            "DEVELOPER_DIR/SDKROOT",
        ),
        "dart" => entry(
            "dart-sdk",
            environment("FLUTTER_ROOT").or_else(|| {
                executable
                    .and_then(|path| path.parent())
                    .and_then(|bin| bin.parent())
                    .map(|root| root.to_string_lossy().into_owned())
            }),
            "FLUTTER_ROOT or inferred from the dart executable",
        ),
        "rustc" | "cargo" | "rustup" => entry(
            "rust-toolchain",
            environment("RUSTUP_HOME").or_else(|| environment("CARGO_HOME")),
            "RUSTUP_HOME/CARGO_HOME",
        ),
        _ => serde_json::Value::Null,
    }
}

fn toolchain_capabilities(name: &str) -> Vec<&'static str> {
    match name {
        "rustc" => vec!["compile-rust", "validate-generated-rust"],
        "cargo" => vec!["build-rust-workspace"],
        "rustup" => vec!["manage-rust-toolchains"],
        "node" => vec!["run-javascript-test-oracle"],
        "npm" => vec!["manage-javascript-packages"],
        "tsc" => vec!["typecheck-typescript-frontend"],
        "python" | "python3" => vec!["ast-syntax-check-python", "run-python-test-oracle"],
        "go" => vec!["build-go-backend", "run-go-test-oracle"],
        "java" | "javac" => vec!["compile-java"],
        "gradle" => vec!["build-java-kotlin-projects"],
        "kotlinc" => vec!["compile-kotlin"],
        "dotnet" => vec!["build-dotnet-projects"],
        "swift" | "swiftc" => vec!["compile-swift"],
        "xcodebuild" => vec!["build-apple-platform-projects"],
        "dart" => vec!["run-dart-tools"],
        "clang" | "clang++" | "gcc" | "g++" => vec!["compile-c-cpp"],
        "cmake" => vec!["configure-c-cpp-builds"],
        "ninja" => vec!["build-c-cpp-projects"],
        _ => Vec::new(),
    }
}

fn run_cache_stats(json: bool) -> Result<(), (i32, String)> {
    let report = cache_report_value();
    if json {
        print_json(&report);
        return Ok(());
    }
    println!("Cache statistics");
    let plan_cache = &report["plan_cache"];
    println!(
        "  plan cache (persistent): {} entries, {} bytes (limits: {} entries / {} bytes)",
        plan_cache["entries"],
        plan_cache["bytes"],
        plan_cache["max_entries"],
        plan_cache["max_bytes"]
    );
    println!(
        "  plan cache schema: v{} ({})",
        plan_cache["schema_version"], plan_cache["schema_status"]
    );
    println!(
        "  plan cache root: {}",
        plan_cache["root"].as_str().unwrap_or("unavailable")
    );
    let module_output_disk = &report["module_output_disk"];
    println!(
        "  module-output disk cache (persistent): {} entries, {} bytes (limits: {} entries / {} bytes)",
        module_output_disk["entries"],
        module_output_disk["bytes"],
        module_output_disk["max_entries"],
        module_output_disk["max_bytes"]
    );
    println!(
        "  module-output disk schema: v{} ({})",
        module_output_disk["schema_version"], module_output_disk["schema_status"]
    );
    println!(
        "  module-output disk root: {}",
        module_output_disk["root"].as_str().unwrap_or("unavailable")
    );
    for snapshot in report["in_process"].as_array().into_iter().flatten() {
        println!(
            "  {}: {} entries, {} bytes, hits={}, misses={}, bypassed={}, evicted={}, corrupted={}",
            snapshot["name"].as_str().unwrap_or("cache"),
            snapshot["entries"],
            snapshot["bytes"],
            snapshot["hits"],
            snapshot["misses"],
            snapshot["bypassed"],
            snapshot["evicted"],
            snapshot["corrupted"]
        );
    }
    println!(
        "  note: in-memory counters belong to this process and start at zero for a CLI invocation."
    );
    Ok(())
}

fn cache_report_value() -> serde_json::Value {
    let mut in_process = universal_application::cache_snapshots();
    in_process.retain(|snapshot| !snapshot.persistent);
    serde_json::json!({
        "schema_version": 1,
        "policy": {
            "key_material": [
                "file content digest",
                "transitive dependency digests (whole-project fingerprint; per module for per-file keys)",
                "compiler version",
                "IR schema version and IR version",
                "frontend/backend plugin identity, version and bundle SHA-256 digest",
                "target configuration",
                "plugin API version",
                "host OS and architecture",
                "project name and output strategy (module output cache)"
            ],
            "integrity": "entries are digest-checked before reuse; corrupt entries are discarded",
            "bounds": "entry and byte caps per cache with oldest-first eviction",
            "schema": "cache keys and the persistent plan cache carry explicit schema versions"
        },
        "environment": universal_application::cache_environment(),
        "in_process": in_process,
        "in_process_note": "In-memory caches belong to the running process; a CLI invocation starts empty.",
        "plan_cache": universal_application::plan_cache_snapshot(),
        "module_output_disk": universal_application::module_output_disk_snapshot(),
        "module_files_disk": universal_application::module_file_disk_snapshot()
    })
}

fn run_cache_inspect(json: bool) -> Result<(), (i32, String)> {
    let entries = universal_application::plan_cache_entries();
    let snapshot = universal_application::plan_cache_snapshot();
    let module_output_entries = universal_application::module_output_disk_entries();
    let module_output = universal_application::module_output_disk_snapshot();
    let module_file_entries = universal_application::module_file_disk_entries();
    let module_files = universal_application::module_file_disk_snapshot();
    let report = serde_json::json!({
        "schema_version": 1,
        "plan_cache": snapshot,
        "entries": entries,
        "module_output_disk": module_output,
        "module_output_disk_entries": module_output_entries,
        "module_files_disk": module_files,
        "module_files_disk_entries": module_file_entries,
    });
    if json {
        print_json(&report);
        return Ok(());
    }
    println!(
        "Plan cache: {} entries, {} bytes at {}",
        snapshot.entries, snapshot.bytes, snapshot.root
    );
    for entry in entries.iter().take(50) {
        println!(
            "  {} ({} bytes, modified {})",
            entry.plan_id, entry.bytes, entry.modified_unix_seconds
        );
    }
    if entries.len() > 50 {
        println!("  ... {} more entries", entries.len() - 50);
    }
    println!(
        "Module-output disk cache: {} entries, {} bytes at {} (schema v{}: {})",
        module_output.entries,
        module_output.bytes,
        module_output.root,
        module_output.schema_version,
        module_output.schema_status
    );
    for entry in module_output_entries.iter().take(50) {
        println!(
            "  {} ({} bytes, modified {})",
            entry.key, entry.bytes, entry.modified_unix_seconds
        );
    }
    if module_output_entries.len() > 50 {
        println!("  ... {} more entries", module_output_entries.len() - 50);
    }
    println!(
        "Per-file module cache: {} entries, {} bytes at {} (schema v{}: {})",
        module_files.entries,
        module_files.bytes,
        module_files.root,
        module_files.schema_version,
        module_files.schema_status
    );
    for entry in module_file_entries.iter().take(50) {
        println!(
            "  {} ({} bytes, modified {})",
            entry.key, entry.bytes, entry.modified_unix_seconds
        );
    }
    if module_file_entries.len() > 50 {
        println!("  ... {} more entries", module_file_entries.len() - 50);
    }
    Ok(())
}

fn run_cache_clear(json: bool, confirmation: Option<&str>) -> Result<(), (i32, String)> {
    if confirmation != Some(CACHE_CLEAR_CONFIRMATION) {
        return Err((
            EXIT_INVALID_ARGUMENT,
            format!("--confirm {CACHE_CLEAR_CONFIRMATION} is required to clear caches"),
        ));
    }
    let module_output_entries = universal_application::module_output_disk_snapshot().entries;
    let removed = universal_application::clear_plan_cache()
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    let report = serde_json::json!({
        "ok": true,
        "schema_version": 1,
        "cleared_plan_cache_entries": removed,
        "cleared_module_output_entries": module_output_entries,
        "in_memory": "not-applicable: process-local caches are empty until work runs"
    });
    if json {
        print_json(&report);
    } else {
        println!(
            "Cleared {removed} persistent plan-cache entr{} and {module_output_entries} module-output entr{}.",
            if removed == 1 { "y" } else { "ies" },
            if module_output_entries == 1 { "y" } else { "ies" }
        );
    }
    Ok(())
}

fn toolchain_report() -> serde_json::Value {
    let dart = probe_toolchain(&[("dart", "--version")]);
    let dart_flutter = serde_json::json!({
        "status": "partially-probed",
        "commands": {
            "dart": dart["commands"]["dart"],
            "flutter": {
                "status": "not-probed",
                "classification": "not-probed",
                "version": null,
                "reason": "Version probing is skipped because first invocation may bootstrap SDK files."
            }
        }
    });
    serde_json::json!({
        "rust": probe_toolchain(&[("rustc", "--version"), ("cargo", "--version"), ("rustup", "--version")]),
        "c_cpp": probe_toolchain(&[
            ("clang", "--version"),
            ("clang++", "--version"),
            ("gcc", "--version"),
            ("g++", "--version"),
            ("cmake", "--version"),
            ("ninja", "--version")
        ]),
        "swift": probe_toolchain(&[
            ("swift", "--version"),
            ("swiftc", "--version"),
            ("xcodebuild", "-version")
        ]),
        "java_kotlin": probe_toolchain(&[
            ("java", "-version"),
            ("javac", "-version"),
            ("gradle", "--version"),
            ("kotlinc", "-version")
        ]),
        "dotnet": probe_toolchain(&[("dotnet", "--version")]),
        "python": probe_toolchain(&[("python", "--version"), ("python3", "--version")]),
        "javascript_typescript": probe_toolchain(&[
            ("node", "--version"),
            ("npm", "--version")
        ]),
        "go": probe_toolchain(&[("go", "version")]),
        "dart_flutter": dart_flutter
    })
}

fn probe_version(program: &str, argument: &str) -> serde_json::Value {
    let executable = resolve_executable(program);
    let mut command = match &executable {
        Some(executable) => std::process::Command::new(executable),
        None => std::process::Command::new(program),
    };
    command.arg(argument);
    let captured = match run_captured_command(command, TOOL_PROBE_TIMEOUT, MAX_TOOL_OUTPUT_BYTES) {
        Ok(captured) => captured,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return serde_json::json!({
                "status":"not-detected",
                "version":null,
                "executable_identity":executable_identity(None)
            })
        }
        Err(error) => {
            return serde_json::json!({
                "status":"probe-failed",
                "version":null,
                "diagnostic":error.to_string(),
                "executable_identity":executable_identity(executable.as_deref())
            })
        }
    };
    if captured.timed_out {
        return serde_json::json!({
            "status":"probe-failed",
            "version":null,
            "diagnostic":"probe exceeded its time limit",
            "executable_identity":executable_identity(executable.as_deref())
        });
    }
    if !captured
        .status
        .as_ref()
        .is_some_and(|status| status.success())
    {
        let detail = if captured.stderr.is_empty() {
            String::from_utf8_lossy(&captured.stdout)
        } else {
            String::from_utf8_lossy(&captured.stderr)
        };
        let diagnostic = detail.trim().chars().take(256).collect::<String>();
        return serde_json::json!({
            "status":"probe-failed",
            "version":null,
            "exit_code":captured.status.as_ref().and_then(|status| status.code()),
            "diagnostic":diagnostic,
            "executable_identity":executable_identity(executable.as_deref())
        });
    }

    let stdout = String::from_utf8_lossy(&captured.stdout);
    let version = if stdout.trim().is_empty() {
        String::from_utf8_lossy(&captured.stderr)
    } else {
        stdout
    }
    .trim()
    .chars()
    .take(512)
    .collect::<String>();
    if version.is_empty() {
        serde_json::json!({
            "status":"version-unavailable",
            "version":null,
            "executable_identity":executable_identity(executable.as_deref())
        })
    } else {
        serde_json::json!({
            "status":"detected",
            "version":version,
            "executable_identity":executable_identity(executable.as_deref())
        })
    }
}

fn probe_npm_version(argument: &str) -> serde_json::Value {
    let direct = probe_version("npm", argument);
    if direct["status"] == "detected" {
        return direct;
    }

    #[cfg(windows)]
    {
        // On Windows npm is a `.cmd` shim (or an extensionless shell script),
        // so CreateProcess cannot run it directly: the direct probe reports
        // `not-detected` or `probe-failed` depending on what PATH exposes.
        // Probing the npm CLI entry point through Node.js needs no shell and
        // is the authoritative check whenever the direct probe is inconclusive.
        probe_npm_via_node(argument, direct)
    }
    #[cfg(not(windows))]
    {
        direct
    }
}

fn probe_xcodebuild(argument: &str) -> serde_json::Value {
    #[cfg(target_os = "macos")]
    {
        probe_version("xcodebuild", argument)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = argument;
        serde_json::json!({
            "status":"platform-unavailable",
            "version":null,
            "reason":"Xcode is available only on macOS through Apple's distribution channels."
        })
    }
}

#[cfg(windows)]
/// Node's module loader mis-handles `\\?\` verbatim paths on Windows (it can
/// try to resolve the drive letter as a bare path), so the npm entry point is
/// passed to the child process as an ordinary drive path.
fn child_module_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

#[cfg(windows)]
fn probe_npm_via_node(argument: &str, fallback: serde_json::Value) -> serde_json::Value {
    let Some(node_executable) = resolve_executable("node") else {
        return fallback;
    };
    let Some(npm_cli) = npm_cli_script(&node_executable) else {
        return serde_json::json!({
            "status":"not-detected",
            "version":null,
            "diagnostic":"npm CLI entry point was not found beside the resolved Node.js executable",
            "executable_identity":executable_identity(Some(&node_executable))
        });
    };

    let mut command = std::process::Command::new(&node_executable);
    command.arg(child_module_path(&npm_cli)).arg(argument);
    let captured = match run_captured_command(command, TOOL_PROBE_TIMEOUT, MAX_TOOL_OUTPUT_BYTES) {
        Ok(captured) => captured,
        Err(error) => {
            return serde_json::json!({
                "status":"probe-failed",
                "version":null,
                "diagnostic":error.to_string(),
                "executable_identity":executable_identity(Some(&node_executable)),
                "tool_entry_point":executable_identity(Some(&npm_cli))
            })
        }
    };
    let runtime_identity = executable_identity(Some(&node_executable));
    let entry_point_identity = executable_identity(Some(&npm_cli));
    if captured.timed_out {
        return serde_json::json!({
            "status":"probe-failed",
            "version":null,
            "diagnostic":"probe exceeded its time limit",
            "executable_identity":runtime_identity,
            "tool_entry_point":entry_point_identity
        });
    }
    if !captured
        .status
        .as_ref()
        .is_some_and(|status| status.success())
    {
        let detail = if captured.stderr.is_empty() {
            String::from_utf8_lossy(&captured.stdout)
        } else {
            String::from_utf8_lossy(&captured.stderr)
        };
        return serde_json::json!({
            "status":"probe-failed",
            "version":null,
            "exit_code":captured.status.as_ref().and_then(|status| status.code()),
            "diagnostic":detail.trim().chars().take(256).collect::<String>(),
            "executable_identity":runtime_identity,
            "tool_entry_point":entry_point_identity
        });
    }

    let stdout = String::from_utf8_lossy(&captured.stdout);
    let version = if stdout.trim().is_empty() {
        String::from_utf8_lossy(&captured.stderr)
    } else {
        stdout
    }
    .trim()
    .chars()
    .take(512)
    .collect::<String>();
    let status = if version.is_empty() {
        "version-unavailable"
    } else {
        "detected"
    };
    serde_json::json!({
        "status":status,
        "version":if version.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(version) },
        "executable_identity":runtime_identity,
        "tool_entry_point":entry_point_identity
    })
}

#[cfg(windows)]
fn npm_cli_script(node_executable: &Path) -> Option<PathBuf> {
    let path = node_executable
        .parent()?
        .join("node_modules")
        .join("npm")
        .join("bin")
        .join("npm-cli.js");
    path.canonicalize().ok().filter(|path| path.is_file())
}

fn resolve_executable(program: &str) -> Option<PathBuf> {
    let path_ext = std::env::var_os("PATHEXT");
    resolve_executable_from_path(
        program,
        std::env::var_os("PATH").as_deref(),
        path_ext.as_deref(),
    )
}

fn resolve_executable_from_path(
    program: &str,
    search_path: Option<&std::ffi::OsStr>,
    path_ext: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let requested = Path::new(program);
    if requested.components().count() > 1 || requested.is_absolute() {
        return requested.canonicalize().ok().filter(|path| path.is_file());
    }

    for directory in std::env::split_paths(search_path?) {
        for candidate in executable_candidates(program, &directory, path_ext) {
            if candidate.is_file() {
                if let Ok(canonical) = candidate.canonicalize() {
                    // Toolchain shims (e.g. rustup's `rustc` symlink) dispatch on
                    // argv[0], so if canonicalization renames the program we keep
                    // the requested name inside the canonical directory. When the
                    // name is unchanged (only case differs on Windows) the
                    // canonical path is authoritative.
                    let requested_name = candidate.file_name();
                    let canonical_name = canonical.file_name();
                    let same_name = match (requested_name, canonical_name) {
                        (Some(requested), Some(resolved)) => {
                            #[cfg(windows)]
                            {
                                requested
                                    .to_string_lossy()
                                    .eq_ignore_ascii_case(&resolved.to_string_lossy())
                            }
                            #[cfg(not(windows))]
                            {
                                requested == resolved
                            }
                        }
                        _ => false,
                    };
                    if same_name {
                        return Some(canonical);
                    }
                    if let (Some(parent), Some(name)) = (canonical.parent(), requested_name) {
                        return Some(parent.join(name));
                    }
                    return Some(canonical);
                }
            }
        }
    }
    None
}

fn executable_candidates(
    program: &str,
    directory: &Path,
    path_ext: Option<&std::ffi::OsStr>,
) -> Vec<PathBuf> {
    let requested = Path::new(program);
    let base = directory.join(requested);
    if requested.extension().is_some() {
        return vec![base];
    }

    #[cfg(windows)]
    {
        let extensions = path_ext
            .map(|extensions| extensions.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_string());
        extensions
            .split(';')
            .filter(|extension| {
                extension.eq_ignore_ascii_case(".COM") || extension.eq_ignore_ascii_case(".EXE")
            })
            .map(|extension| base.with_extension(extension.trim_start_matches('.')))
            .collect()
    }
    #[cfg(not(windows))]
    {
        let _ = path_ext;
        vec![base]
    }
}

fn executable_identity(executable: Option<&Path>) -> serde_json::Value {
    let mut identity = executable_identity_inner(executable);
    if let Some(object) = identity.as_object_mut() {
        object.insert(
            "publisher_signature".to_string(),
            serde_json::json!("not-verified"),
        );
    }
    identity
}

fn executable_identity_inner(executable: Option<&Path>) -> serde_json::Value {
    let Some(executable) = executable else {
        return serde_json::json!({
            "status":"unavailable",
            "path":null,
            "sha256":null,
            "size_bytes":null,
            "diagnostic":"executable path could not be resolved from PATH"
        });
    };

    let path = executable.to_string_lossy();
    let metadata = match std::fs::metadata(executable) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => {
            return serde_json::json!({
                "status":"unavailable",
                "path":path,
                "sha256":null,
                "size_bytes":null,
                "diagnostic":"resolved executable is not a regular file"
            })
        }
        Err(error) => {
            return serde_json::json!({
                "status":"unavailable",
                "path":path,
                "sha256":null,
                "size_bytes":null,
                "diagnostic":error.to_string()
            })
        }
    };
    let size_bytes = metadata.len();
    if size_bytes > MAX_TOOLCHAIN_IDENTITY_BYTES {
        return serde_json::json!({
            "status":"unavailable",
            "path":path,
            "sha256":null,
            "size_bytes":size_bytes,
            "diagnostic":"executable exceeds the 256 MiB fingerprint limit"
        });
    }

    let mut file = match std::fs::File::open(executable) {
        Ok(file) => file,
        Err(error) => {
            return serde_json::json!({
                "status":"unavailable",
                "path":path,
                "sha256":null,
                "size_bytes":size_bytes,
                "diagnostic":error.to_string()
            })
        }
    };
    let mut hasher = Sha256::new();
    let mut buffer = [0; 8192];
    let mut bytes_read = 0u64;
    loop {
        let count = match file.read(&mut buffer) {
            Ok(count) => count,
            Err(error) => {
                return serde_json::json!({
                    "status":"unavailable",
                    "path":path,
                    "sha256":null,
                    "size_bytes":size_bytes,
                    "diagnostic":error.to_string()
                })
            }
        };
        if count == 0 {
            break;
        }
        bytes_read += count as u64;
        if bytes_read > MAX_TOOLCHAIN_IDENTITY_BYTES {
            return serde_json::json!({
                "status":"unavailable",
                "path":path,
                "sha256":null,
                "size_bytes":bytes_read,
                "diagnostic":"executable exceeds the 256 MiB fingerprint limit"
            });
        }
        hasher.update(&buffer[..count]);
    }

    serde_json::json!({
        "status":"fingerprinted",
        "path":path,
        "sha256":format!("{:x}", hasher.finalize()),
        "size_bytes":bytes_read
    })
}

fn version_of(program: &str, argument: &str) -> Option<String> {
    let executable = resolve_executable(program)?;
    let mut command = std::process::Command::new(executable);
    command.arg(argument);
    let captured = run_captured_command(command, TOOL_PROBE_TIMEOUT, MAX_TOOL_OUTPUT_BYTES).ok()?;
    if captured.timed_out
        || !captured
            .status
            .as_ref()
            .is_some_and(|status| status.success())
    {
        return None;
    }
    let stdout = String::from_utf8_lossy(&captured.stdout);
    Some(if stdout.trim().is_empty() {
        String::from_utf8_lossy(&captured.stderr).trim().to_string()
    } else {
        stdout.trim().to_string()
    })
}

fn candidate_project_roots(
    root: &Path,
    candidate_manifests: &[String],
) -> Result<Vec<PathBuf>, String> {
    let mut candidates = std::collections::BTreeSet::new();
    for manifest in candidate_manifests {
        let relative = Path::new(manifest);
        let parent = relative.parent().unwrap_or_else(|| Path::new("."));
        let path = root.join(parent);
        let canonical = canonicalize_root(&path).map_err(|error| error.to_string())?;
        candidates.insert(canonical);
    }
    Ok(candidates.into_iter().collect())
}

fn resolve_prompted_project_path(root: &Path, input: &str) -> Result<PathBuf, String> {
    let input = input.trim_matches(|character| character == '"' || character == '\'');
    let path = Path::new(input);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    canonicalize_root(&path).map_err(|error| error.to_string())
}

fn select_project_root(
    current_root: &Path,
    candidate_manifests: &[String],
) -> Result<PathBuf, (i32, String)> {
    let candidates = candidate_project_roots(current_root, candidate_manifests)
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?;
    let candidates = candidates
        .into_iter()
        .filter(|candidate| candidate != current_root)
        .collect::<Vec<_>>();

    if candidates.is_empty() {
        if candidate_manifests.is_empty() {
            let default_root = current_root.to_string_lossy().to_string();
            let path = prompt_line(
                &format!(
                    "No project manifests were found. Project path [{}]: ",
                    default_root
                ),
                Some(&default_root),
            )
            .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
            return resolve_prompted_project_path(current_root, &path)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error));
        }
        return Ok(current_root.to_path_buf());
    }

    println!("Choose a project root:");
    println!("  0. {}", current_root.display());
    for (index, candidate) in candidates.iter().enumerate() {
        println!("  {}. {}", index + 1, candidate.display());
    }
    let selection =
        prompt_line("Selection [0]: ", Some("0")).map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
    let index = selection.parse::<usize>().map_err(|_| {
        (
            EXIT_INVALID_ARGUMENT,
            "project selection must be one of the displayed numbers".to_string(),
        )
    })?;
    if index == 0 {
        return Ok(current_root.to_path_buf());
    }
    candidates.get(index - 1).cloned().ok_or((
        EXIT_INVALID_ARGUMENT,
        "project selection is outside the displayed range".to_string(),
    ))
}

fn run_wizard(app: &UniversalApplication) -> Result<(), (i32, String)> {
    let cwd = std::env::current_dir()
        .and_then(|path| path.canonicalize())
        .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
    println!("UNIVERSAL - Deterministic Project Compiler");
    println!("Current directory: {}", cwd.display());
    let initial_analysis = app
        .analyze(&cwd)
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    let project_root = select_project_root(&cwd, &initial_analysis.data.candidate_projects)?;
    let analysis = if project_root == cwd {
        initial_analysis
    } else {
        app.analyze(&project_root)
            .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?
    };
    print_human_analysis(&analysis.data);

    println!("Choose an operation:");
    println!("  1. Analyze only");
    println!("  2. Convert the project");
    println!("  3. Create a project from a structured scaffold spec");
    println!("  4. Choose a different project");
    println!("  5. Preview a plan from a spec file (read-only)");
    println!("  6. Show project history, plugins and toolchains");
    println!("  7. Validate an existing output directory");
    let action =
        prompt_line("Selection [1]: ", Some("1")).map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
    match action.as_str() {
        "1" => Ok(()),
        "2" => run_conversion_wizard(app, &project_root),
        "4" => {
            let path = prompt_line("Project path: ", None)
                .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
            let new_path = resolve_prompted_project_path(&cwd, &path)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?;
            let new_analysis = app
                .analyze(&new_path)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            print_human_analysis(&new_analysis.data);
            Ok(())
        }
        "3" => {
            println!("Select scaffold targets:");
            println!("  1. Frontend only (React + TypeScript)");
            println!("  2. Backend only (Python + FastAPI)");
            println!("  3. Frontend and backend");
            let targets = prompt_line("Selection [3]: ", Some("3"))
                .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
            let selection = match targets.as_str() {
                "1" => ScaffoldTargets::Frontend,
                "2" => ScaffoldTargets::Backend,
                "3" => ScaffoldTargets::FrontendAndBackend,
                _ => {
                    return Err((
                        EXIT_INVALID_ARGUMENT,
                        "select 1, 2, or 3 for scaffold targets".to_string(),
                    ));
                }
            };
            let name = prompt_line(
                "Project name [universal-project]: ",
                Some("universal-project"),
            )
            .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
            let output = default_scaffold_output(&project_root);
            let text = example_spec_for_targets(&name, selection)
                .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
            let spec = validate_and_parse(&text)
                .map_err(|error| (EXIT_INVALID_ARGUMENT, error.to_string()))?;
            let confirm = prompt_line(
                &format!("Generate scaffold into {}? [Y/n]: ", output.display()),
                Some("y"),
            )
            .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
            match confirm.to_ascii_lowercase().as_str() {
                "y" | "yes" => {
                    let result = app
                        .scaffold(&spec, &output)
                        .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
                    println!("Scaffold generated: {}", result.data.destination);
                }
                "n" | "no" => {}
                _ => {
                    return Err((EXIT_INVALID_ARGUMENT, "answer yes or no".to_string()));
                }
            }
            Ok(())
        }
        "5" => {
            let spec = prompt_line("Spec file path: ", None)
                .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
            let output = prompt_line("Output directory (optional): ", Some(""))
                .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
            let output = if output.trim().is_empty() {
                None
            } else {
                Some(PathBuf::from(output))
            };
            run_plan(
                app,
                Some(project_root),
                Some(PathBuf::from(spec)),
                output,
                false,
                None,
            )
        }
        "6" => {
            let history = app
                .list_history(&project_root)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
            println!("History ({} record(s)):", history.len());
            for entry in history.iter().take(10) {
                println!(
                    "  - {} {} [{}] ({} modified)",
                    entry.operation,
                    entry.destination.display(),
                    entry.build_status.as_deref().unwrap_or("not-run"),
                    entry.modified_at_unix_seconds
                );
            }
            println!("Plugins:");
            for plugin in app.list_plugins() {
                println!("  - {} ({}, {})", plugin.id, plugin.kind, plugin.status);
            }
            println!("Toolchains:");
            let report = toolchain_report();
            println!("{}", format_toolchain_report(&report)?);
            Ok(())
        }
        "7" => {
            let path = prompt_line("Output directory: ", None)
                .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
            let run = prompt_line("Run fixed compile checks? [y/N]: ", Some("n"))
                .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
            if matches!(run.to_ascii_lowercase().as_str(), "y" | "yes") {
                let confirmation = prompt_line(
                    "Type UNIVERSAL-VALIDATE-CONFIRMED to execute the fixed checks: ",
                    None,
                )
                .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
                run_validate(Path::new(&path), false, true, true, Some(&confirmation))
            } else {
                run_validate(Path::new(&path), false, false, false, None)
            }
        }
        _ => Err((
            EXIT_INVALID_ARGUMENT,
            "select 1, 2, 3, 4, 5, 6, or 7".to_string(),
        )),
    }
}

fn parse_multi_selection(input: &str, max: usize) -> Result<Vec<usize>, String> {
    if input.trim().is_empty() {
        return Ok((1..=max).collect());
    }
    let mut selected = BTreeSet::new();
    for part in input.split(',') {
        let index = part
            .trim()
            .parse::<usize>()
            .map_err(|_| "selection must be comma-separated numbers".to_string())?;
        if index == 0 || index > max {
            return Err(format!("selection {index} is outside the displayed range"));
        }
        selected.insert(index);
    }
    Ok(selected.into_iter().collect())
}

fn conversion_spec_for_selection(
    project_name: &str,
    selection: &[usize],
) -> Result<universal_core::ArchitectureSpec, String> {
    let target =
        |language: &str, framework: Option<&str>, platform: &str| universal_core::TargetSpec {
            language: language.to_string(),
            framework: framework.map(str::to_string),
            platform: Some(platform.to_string()),
        };
    let mut targets = BTreeMap::new();
    match selection {
        [1] => {
            targets.insert(
                "backend".to_string(),
                target("python", Some("pydantic"), "server"),
            );
        }
        [2] => {
            targets.insert("backend".to_string(), target("rust", None, "library"));
        }
        [1, 2] => {
            targets.insert(
                "backend".to_string(),
                target("python", Some("pydantic"), "server"),
            );
            targets.insert("shared".to_string(), target("rust", None, "library"));
        }
        [3] => {
            targets.insert(
                "backend".to_string(),
                target("python", Some("dataclasses"), "server"),
            );
        }
        [4] => {
            targets.insert(
                "backend".to_string(),
                target("rust", Some("module"), "library"),
            );
        }
        [5] => {
            targets.insert("backend".to_string(), target("go", Some("module"), "library"));
        }
        [3, 4] => {
            targets.insert(
                "backend".to_string(),
                target("python", Some("dataclasses"), "server"),
            );
            targets.insert(
                "shared".to_string(),
                target("rust", Some("module"), "library"),
            );
        }
        [3, 5] => {
            targets.insert(
                "backend".to_string(),
                target("python", Some("dataclasses"), "server"),
            );
            targets.insert("shared".to_string(), target("go", Some("module"), "library"));
        }
        [4, 5] => {
            targets.insert(
                "backend".to_string(),
                target("rust", Some("module"), "library"),
            );
            targets.insert("shared".to_string(), target("go", Some("module"), "library"));
        }
        _ => {
            return Err(
                "targets must be one or two of {1}, {2} (DTO) or {3}, {4}, {5} (module); DTO and module targets cannot be mixed"
                    .to_string(),
            )
        }
    }
    Ok(universal_core::ArchitectureSpec {
        schema_version: 1,
        project_name: project_name.to_string(),
        mode: "convert".to_string(),
        targets,
        output_strategy: "new-directory".to_string(),
    })
}

fn inferred_source_ecosystem(analysis: &universal_core::ProjectAnalysis) -> &'static str {
    if analysis.languages.iter().any(|language| {
        matches!(
            language.name.as_str(),
            "TypeScript" | "JavaScript/TypeScript" | "JavaScript"
        )
    }) {
        "npm"
    } else if analysis
        .languages
        .iter()
        .any(|language| language.name == "Rust")
    {
        "cargo"
    } else if analysis
        .languages
        .iter()
        .any(|language| language.name == "Python")
    {
        "pip"
    } else if analysis
        .languages
        .iter()
        .any(|language| language.name == "Go")
    {
        "go"
    } else {
        "npm"
    }
}

fn target_ecosystems(spec: &universal_core::ArchitectureSpec) -> Vec<&'static str> {
    let mut ecosystems = BTreeSet::new();
    for target in spec.targets.values() {
        if target.language.eq_ignore_ascii_case("python") {
            ecosystems.insert("pip");
        } else if target.language.eq_ignore_ascii_case("rust") {
            ecosystems.insert("cargo");
        }
    }
    ecosystems.into_iter().collect()
}

/// Synthesizes a version-2 conversion specification from the wizard's
/// resolved inventory selection and legacy target choices. Output
/// directories keep the legacy `backend`/`shared` role names so the
/// single-language multi-target layout stays byte-compatible.
fn synthesized_conversion_spec(
    project_name: &str,
    resolution: &universal_project::SelectionResolution,
    spec: &universal_core::ArchitectureSpec,
    components_explicit: bool,
    languages_explicit: bool,
) -> universal_config::ConversionSpec {
    let sources = if languages_explicit {
        universal_config::SourceSelectionSpec {
            selection: universal_config::SourceSelectionKind::Languages,
            languages: resolution.languages.clone(),
            components: Vec::new(),
            unsupported_policy: universal_config::UnsupportedSourcePolicy::Fail,
        }
    } else if components_explicit {
        universal_config::SourceSelectionSpec {
            selection: universal_config::SourceSelectionKind::Components,
            languages: Vec::new(),
            components: resolution.components.clone(),
            unsupported_policy: universal_config::UnsupportedSourcePolicy::Fail,
        }
    } else {
        universal_config::SourceSelectionSpec::default()
    };
    universal_config::ConversionSpec {
        schema_version: 2,
        project_name: project_name.to_string(),
        mode: "convert".to_string(),
        sources,
        conversion: universal_config::ConversionSettings {
            mode: universal_config::ConversionMode::Fanout,
            publication: universal_config::PublicationPolicy::Atomic,
        },
        outputs: spec
            .targets
            .iter()
            .map(|(role, target)| universal_config::OutputSpec {
                id: role.clone(),
                language: target.language.clone(),
                framework: target.framework.clone(),
                platform: target.platform.clone(),
                profile: None,
                directory: role.clone(),
                options: BTreeMap::new(),
            })
            .collect(),
        output_strategy: "new-directory".to_string(),
        legacy_targets: BTreeMap::new(),
    }
}

fn run_conversion_wizard(app: &UniversalApplication, root: &Path) -> Result<(), (i32, String)> {
    let analysis = app
        .analyze(root)
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    let project_name = root
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("universal-project")
        .to_string();

    // Inventory-driven selection: components and language groups come from
    // the shared project inventory, and the choices below resolve through
    // SelectionRequest so they actually restrict the conversion.
    let inventory = universal_project::read_project_inventory(root)
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    let group_supported = |group: &universal_project::LanguageGroup| {
        universal_project::frontend_descriptor(&group.language).is_some()
            || matches!(group.frontend_status.as_str(), "SEMANTIC" | "PARTIAL")
    };
    println!("Detected source components:");
    for (index, component) in inventory.components.iter().enumerate() {
        let languages = component
            .language_groups
            .iter()
            .filter_map(|id| inventory.language_group(id))
            .map(|group| {
                format!(
                    "{} [{}]",
                    group.language,
                    if group_supported(group) {
                        "semantic frontend available"
                    } else {
                        "identified only; no semantic frontend"
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let root_display = if component.root.is_empty() {
            "."
        } else {
            component.root.as_str()
        };
        println!(
            "  {}. {} ({}) - {}",
            index + 1,
            component.id,
            root_display,
            if languages.is_empty() {
                "no language groups".to_string()
            } else {
                languages
            }
        );
    }
    println!("Language groups:");
    for (index, group) in inventory.language_groups.iter().enumerate() {
        println!(
            "  {}. {} [{}] - {} file(s), components: {}",
            index + 1,
            group.language,
            group.frontend_status,
            group.files.len(),
            group.component_ids.join(", ")
        );
    }
    let component_selection = prompt_line(
        "Select source components (comma separated) [all]: ",
        Some(""),
    )
    .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
    let component_selection =
        parse_multi_selection(&component_selection, inventory.components.len())
            .map_err(|error| (EXIT_INVALID_ARGUMENT, error))?;
    let language_selection = prompt_line(
        "Select source languages (comma separated) [all]: ",
        Some(""),
    )
    .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
    let language_selection =
        parse_multi_selection(&language_selection, inventory.language_groups.len())
            .map_err(|error| (EXIT_INVALID_ARGUMENT, error))?;
    let components_explicit = component_selection.len() != inventory.components.len();
    let languages_explicit = language_selection.len() != inventory.language_groups.len();
    let selection_request = universal_project::SelectionRequest {
        components: if components_explicit {
            component_selection
                .iter()
                .map(|index| inventory.components[*index - 1].id.clone())
                .collect()
        } else {
            Vec::new()
        },
        languages: if languages_explicit {
            language_selection
                .iter()
                .map(|index| inventory.language_groups[*index - 1].language.clone())
                .collect()
        } else {
            Vec::new()
        },
        include: Vec::new(),
        exclude: Vec::new(),
        files: Vec::new(),
    };
    let resolution = selection_request
        .resolve(&inventory)
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    println!(
        "Selected {} source file(s) in language(s): {}",
        resolution.selected_paths.len(),
        resolution.languages.join(", ")
    );

    println!("Compatible target languages (all partial):");
    println!("  1. Python + Pydantic DTOs (TypeScript interfaces only)");
    println!("  2. Rust struct DTOs (TypeScript interfaces only)");
    println!("  3. Python + dataclasses module");
    println!("  4. Rust module");
    println!("  5. Go module");
    let has_typescript = analysis
        .data
        .languages
        .iter()
        .any(|language| language.name == "TypeScript");
    let spec = loop {
        let selection = prompt_line(
            "Select one or more targets (comma separated) [1]: ",
            Some("1"),
        )
        .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
        let selection =
            parse_multi_selection(&selection, 5).map_err(|error| (EXIT_INVALID_ARGUMENT, error))?;
        match conversion_spec_for_selection(&project_name, &selection) {
            Ok(spec) if !has_typescript && !universal_application::is_module_spec(&spec) => {
                println!(
                    "Compatibility warning: the DTO targets require TypeScript interface sources; select a module target (3-5) for this project."
                );
            }
            Ok(spec) => break spec,
            Err(message) => println!("Compatibility warning: {message}"),
        }
    };

    // Route selection: mixed-language selections, multi-target module
    // conversions, and selections narrowed by component/language run through
    // the version-2 conversion service. A single-language, unrestricted,
    // single-target module conversion (and every DTO conversion) keeps the
    // existing legacy flow byte-for-byte.
    let all_translatable_paths = inventory
        .files
        .iter()
        .filter(|file| file.translatable)
        .map(|file| file.relative_path.clone())
        .collect::<BTreeSet<_>>();
    let unrestricted = resolution
        .selected_paths
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        == all_translatable_paths;
    let use_v2 = universal_application::is_module_spec(&spec)
        && (resolution.languages.len() > 1 || spec.targets.len() > 1 || !unrestricted);
    let v2_spec = if use_v2 {
        Some(synthesized_conversion_spec(
            &project_name,
            &resolution,
            &spec,
            components_explicit,
            languages_explicit,
        ))
    } else {
        None
    };

    // Compatibility matrix/preflight for module routes, shown before any
    // output prompt or confirmation. Under the fail policy a blocked cell
    // aborts the wizard without writing anything. DTO conversions predate
    // the module-pair evidence list and keep their plan-preview flow.
    if universal_application::is_module_spec(&spec) {
        let outputs = match &v2_spec {
            Some(v2) => v2.outputs.clone(),
            None => universal_config::adapt_v1_spec(&spec).outputs,
        };
        let matrix = universal_application::compatibility_matrix(
            &inventory,
            &resolution,
            &outputs,
            universal_config::UnsupportedSourcePolicy::Fail,
        );
        println!("Compatibility matrix:");
        if let Some(cells) = matrix["cells"].as_array() {
            for cell in cells {
                let diagnostics = cell["diagnostics"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|value| value.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                println!(
                    "  {} -> {} [{}]{}",
                    cell["source_language"].as_str().unwrap_or("-"),
                    cell["target_id"].as_str().unwrap_or("-"),
                    cell["status"].as_str().unwrap_or("-"),
                    if diagnostics.is_empty() {
                        String::new()
                    } else {
                        format!(" ({diagnostics})")
                    }
                );
            }
        }
        let blocked = matrix["blocked_cells"].as_u64().unwrap_or(0);
        match universal_application::preflight_decision(
            &matrix,
            universal_config::UnsupportedSourcePolicy::Fail,
        ) {
            Ok(decision) => println!(
                "Preflight: {} (blocked cells: {})",
                decision["status"].as_str().unwrap_or("compatible"),
                blocked
            ),
            Err(message) => {
                println!("Preflight: refused (blocked cells: {blocked})");
                return Err((EXIT_UNSUPPORTED, message));
            }
        }
        if use_v2 {
            println!(
                "Note: version-2 multi-output conversion does not accept plugin prompts; use `convert --spec` for plugin dispatch."
            );
        }
    }

    let source_language = if universal_application::is_module_spec(&spec) && !use_v2 {
        let suggested = if resolution.languages.len() == 1 {
            SourceLanguageSelection::parse(&resolution.languages[0]).ok()
        } else {
            None
        };
        let prompt = match suggested {
            Some(language) => format!("Source language [{}]: ", language.id()),
            None => {
                "Source language (typescript, javascript, python, go, java, rust) [auto-detect]: "
                    .to_string()
            }
        };
        let answer =
            prompt_line(&prompt, Some("")).map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
        if answer.trim().is_empty() {
            suggested
        } else {
            Some(
                SourceLanguageSelection::parse(answer.trim())
                    .map_err(|error| (EXIT_INVALID_ARGUMENT, error))?,
            )
        }
    } else {
        None
    };

    let (resolver, validator) = if universal_application::is_module_spec(&spec) && !use_v2 {
        let resolver_id = prompt_line("Dependency resolver plugin [none]: ", Some(""))
            .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
        let resolver = if resolver_id.trim().is_empty() {
            None
        } else {
            Some(
                dynamic_dependency_resolver(resolver_id.trim())
                    .map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?,
            )
        };
        let validator_id = prompt_line("Output validator plugin [none]: ", Some(""))
            .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
        let validator = if validator_id.trim().is_empty() {
            None
        } else {
            Some(
                dynamic_validator(validator_id.trim())
                    .map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?,
            )
        };
        (resolver, validator)
    } else {
        (None, None)
    };

    println!("Dependency mapping:");
    if analysis.data.dependencies.is_empty() {
        println!("  (no dependencies were inventoried)");
    } else if let Some(resolver) = &resolver {
        let resolution = universal_application::resolve_project_dependencies(
            resolver,
            &analysis.data,
            &universal_application::target_ecosystems(&spec),
        )
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
        for mapping in &resolution.mappings {
            println!(
                "  {} ({} -> {}): {} [{}] {}",
                mapping.source,
                mapping.source_ecosystem,
                mapping.target_ecosystem,
                mapping.target.as_deref().unwrap_or("-"),
                mapping.status,
                mapping.note
            );
        }
        for diagnostic in &resolution.diagnostics {
            println!("  {}: {}", diagnostic.code, diagnostic.message);
        }
    } else {
        let source_ecosystem = inferred_source_ecosystem(&analysis.data);
        for ecosystem in target_ecosystems(&spec) {
            for mapping in universal_application::map_dependencies(
                &analysis.data.dependencies,
                source_ecosystem,
                ecosystem,
            ) {
                println!(
                    "  {} ({} -> {}): {} [{}] {}",
                    mapping.source,
                    mapping.source_ecosystem,
                    mapping.target_ecosystem,
                    mapping.target.as_deref().unwrap_or("-"),
                    mapping.resolution,
                    mapping.note
                );
            }
        }
    }

    if use_v2 {
        println!("Conversion plan preview:");
        println!("  Mode: version-2 multi-output (fanout/atomic)");
        if let Some(v2) = &v2_spec {
            for output in &v2.outputs {
                println!(
                    "  Output {}: {} -> {}",
                    output.id, output.language, output.directory
                );
            }
        }
    } else {
        let plan = match resolver.as_ref() {
            Some(resolver) => app.create_plan_with_dependency_resolver(root, &spec, resolver),
            None => app.create_plan(root, &spec),
        }
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
        println!("Conversion plan preview:");
        println!("  Plan ID: {}", plan.data.plan_id);
        println!("  Compatibility: {}", plan.data.compatibility);
        println!("  Operations: {}", plan.data.operations.len());
        for feature in &plan.data.ir.unsupported_features {
            println!("  Unsupported: {feature}");
        }
        for diagnostic in &plan.data.diagnostics {
            println!("  {}: {}", diagnostic.code, diagnostic.message);
        }
    }

    let default_output = default_scaffold_output(root);
    let default_output_text = default_output.to_string_lossy().to_string();
    let output = prompt_line(
        &format!("Output directory [{default_output_text}]: "),
        Some(&default_output_text),
    )
    .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
    let destination = PathBuf::from(output);
    if destination.exists() {
        return Err((
            EXIT_OUTPUT_CONFLICT,
            format!("{} already exists", destination.display()),
        ));
    }
    let confirm = prompt_line("Execute this conversion? [y/N]: ", Some("n"))
        .map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
    if !matches!(confirm.to_ascii_lowercase().as_str(), "y" | "yes") {
        println!("Conversion was not executed.");
        return Ok(());
    }

    let (target, diagnostics, next_actions) = if use_v2 {
        let v2 = v2_spec
            .as_ref()
            .expect("v2 route carries a synthesized spec");
        let result = app
            .convert_module_for_conversion_spec(root, v2, &destination)
            .map_err(|error| match error {
                universal_application::ApplicationError::UnsafeOutput(_) => {
                    (EXIT_OUTPUT_CONFLICT, error.to_string())
                }
                universal_application::ApplicationError::Unsupported(_) => {
                    (EXIT_UNSUPPORTED, error.to_string())
                }
                universal_application::ApplicationError::Project(_) => {
                    (EXIT_FAILED_PREFLIGHT, error.to_string())
                }
                _ => (EXIT_INTERNAL_ERROR, error.to_string()),
            })?;
        (result.data.target, result.diagnostics, result.next_actions)
    } else if universal_application::is_module_spec(&spec) {
        let source_frontend = source_language.map(SourceLanguageFrontend::new);
        let frontend = source_frontend
            .as_ref()
            .map(|frontend| frontend as &dyn universal_application::ExternalFrontend);
        let result = if resolver.is_some() || validator.is_some() || frontend.is_some() {
            app.convert_typescript_module_for_spec_with_plugins(
                root,
                &spec,
                &destination,
                universal_application::ModulePluginSet {
                    frontend,
                    backend: None,
                    dependency_resolver: resolver.as_ref().map(|resolver| {
                        resolver as &dyn universal_application::ExternalDependencyResolver
                    }),
                    validator: validator.as_ref().map(|validator| {
                        validator as &dyn universal_application::ExternalValidator
                    }),
                    bundle_identity: universal_application::PluginBundleIdentity {
                        dependency_resolver: resolver
                            .as_ref()
                            .map(|resolver| resolver.bundle_digest.as_str()),
                        validator: validator
                            .as_ref()
                            .map(|validator| validator.bundle_digest.as_str()),
                    },
                },
            )
        } else {
            app.convert_typescript_module_for_spec(root, &spec, &destination)
        }
        .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
        (result.data.target, result.diagnostics, result.next_actions)
    } else {
        let result = app
            .convert_typescript_dtos_for_spec(root, &spec, &destination)
            .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
        (result.data.target, result.diagnostics, result.next_actions)
    };
    println!(
        "Conversion completed for {target}: {}",
        destination.display()
    );
    for diagnostic in diagnostics {
        println!("  {}: {}", diagnostic.code, diagnostic.message);
    }
    for action in next_actions {
        println!("  next: {action}");
    }
    println!("Known semantic differences: docs/SEMANTIC-COMPATIBILITY.md");

    let validation_targets = output_validation_targets(&destination);
    println!("Output inspection:");
    println!(
        "  frontend present: {}",
        destination.join("frontend").join("package.json").is_file()
    );
    println!(
        "  python backend present: {}",
        validation_targets.python_backend_present
    );
    println!(
        "  go module directories: {}",
        validation_targets.go_modules.len()
    );
    println!("  rust models: {}", validation_targets.rust_models.len());
    println!(
        "  rust module crates: {}",
        validation_targets.rust_crates.len()
    );
    println!(
        "  build status: not-run (run `universal validate {} --run --allow-execution --confirm UNIVERSAL-VALIDATE-CONFIRMED` explicitly)",
        destination.display()
    );
    println!(
        "Conversion report: {}",
        destination.join("universal-report.md").display()
    );
    println!(
        "Manifest: {}",
        destination.join("universal.manifest.json").display()
    );
    Ok(())
}

fn prompt_line(prompt: &str, default: Option<&str>) -> Result<String, String> {
    print!("{prompt}");
    io::stdout().flush().map_err(|error| error.to_string())?;
    let mut input = String::new();
    let bytes_read = io::stdin()
        .read_line(&mut input)
        .map_err(|error| error.to_string())?;
    if bytes_read == 0 {
        return Err("input ended before the prompt was answered".to_string());
    }
    let input = input.trim();
    if input.is_empty() {
        return default
            .map(str::to_string)
            .ok_or_else(|| "a response is required".to_string());
    }
    Ok(input.to_string())
}

/// Plugin selections for one MCP conversion job. They are dispatched in the
/// job's worker thread through the same application services the CLI uses, so
/// workspace confinement, authorization and approval rules are unchanged.
#[derive(Clone, Debug, Default)]
struct ConversionPluginOptions {
    source_language: Option<SourceLanguageSelection>,
    frontend_plugin: Option<String>,
    backend_plugin: Option<String>,
    dependency_plugin: Option<String>,
    validator_plugin: Option<String>,
}

impl ConversionPluginOptions {
    /// Arguments that round-trip the selection through
    /// `universal_start_conversion` (used by job retry).
    fn to_arguments(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut arguments = serde_json::Map::new();
        if let Some(language) = self.source_language {
            arguments.insert("source_language".to_string(), language.id().into());
        }
        for (name, value) in [
            ("frontend_plugin", &self.frontend_plugin),
            ("backend_plugin", &self.backend_plugin),
            ("dependency_plugin", &self.dependency_plugin),
            ("validator_plugin", &self.validator_plugin),
        ] {
            if let Some(value) = value {
                arguments.insert(name.to_string(), value.clone().into());
            }
        }
        arguments
    }
}

fn optional_job_string(
    arguments: &serde_json::Value,
    name: &str,
) -> Result<Option<String>, serde_json::Value> {
    match arguments.get(name) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(value)) if !value.trim().is_empty() => {
            Ok(Some(value.clone()))
        }
        Some(_) => Err(error_value(
            "invalid_arguments",
            &format!("{name} must be a non-empty string"),
        )),
    }
}

/// Parses and validates the plugin arguments of a conversion job against its
/// spec. Pure checks run here; installed-plugin existence is checked by
/// [`preflight_plugin_selection`] before a job is created.
fn conversion_plugin_options(
    arguments: &serde_json::Value,
    spec: &universal_core::ArchitectureSpec,
) -> Result<ConversionPluginOptions, serde_json::Value> {
    let source_language = match optional_job_string(arguments, "source_language")? {
        Some(value) => Some(
            SourceLanguageSelection::parse(&value)
                .map_err(|error| error_value("invalid_arguments", &error))?,
        ),
        None => None,
    };
    let options = ConversionPluginOptions {
        source_language,
        frontend_plugin: optional_job_string(arguments, "frontend_plugin")?,
        backend_plugin: optional_job_string(arguments, "backend_plugin")?,
        dependency_plugin: optional_job_string(arguments, "dependency_plugin")?,
        validator_plugin: optional_job_string(arguments, "validator_plugin")?,
    };
    if options.source_language.is_some() && options.frontend_plugin.is_some() {
        return Err(error_value(
            "invalid_arguments",
            "source_language and frontend_plugin both select the source frontend; use only one",
        ));
    }
    if !universal_application::is_module_spec(spec) {
        if options.source_language.is_some()
            || options.frontend_plugin.is_some()
            || options.backend_plugin.is_some()
            || options.dependency_plugin.is_some()
            || options.validator_plugin.is_some()
        {
            return Err(error_value(
                "unsupported_job",
                "source_language, frontend_plugin, backend_plugin, dependency_plugin and validator_plugin are dispatched by module conversion; this DTO conversion has no such stage",
            ));
        }
        return Ok(options);
    }
    if let Some(language) = options.source_language {
        if external_module_plugin_id(spec).is_some() {
            return Err(error_value(
                "invalid_arguments",
                &format!(
                    "source_language `{}` cannot be combined with an external module backend target",
                    language.id()
                ),
            ));
        }
    }
    match (&options.backend_plugin, external_module_plugin_id(spec)) {
        (Some(requested), Some(target)) if requested == &target => {}
        (Some(requested), Some(target)) => {
            return Err(error_value(
                "invalid_arguments",
                &format!(
                    "backend_plugin `{requested}` does not match the spec's plugin target `{target}`"
                ),
            ))
        }
        (Some(_), None) => {
            return Err(error_value(
                "invalid_arguments",
                "backend_plugin requires a module spec whose target selects that plugin (framework = \"plugin:<id>\")",
            ))
        }
        (None, Some(_)) => {
            return Err(error_value(
                "plugin_dispatch_unavailable",
                "this module spec selects a dynamic backend plugin; pass backend_plugin with the same id to dispatch it",
            ))
        }
        (None, None) => {}
    }
    Ok(options)
}

/// Rejects plugin IDs that are not installed or have the wrong kind before a
/// job is created, so the caller receives a structured error immediately.
fn preflight_plugin_selection(options: &ConversionPluginOptions) -> Result<(), serde_json::Value> {
    let selections = [
        (options.frontend_plugin.as_deref(), "language_frontend"),
        (options.backend_plugin.as_deref(), "target_backend"),
        (options.dependency_plugin.as_deref(), "dependency_mapper"),
        (options.validator_plugin.as_deref(), "validator"),
    ];
    let requested = selections
        .iter()
        .filter_map(|(id, kind)| id.map(|id| (id, *kind)))
        .collect::<Vec<_>>();
    if requested.is_empty() {
        return Ok(());
    }
    let store = plugin_store().map_err(|error| error_value("plugin_store_failed", &error))?;
    let plugins = store
        .discover()
        .map_err(|error| error_value("plugin_store_failed", &error.to_string()))?;
    for (id, expected_kind) in requested {
        match plugins.iter().find(|plugin| plugin.manifest.id == id) {
            Some(plugin) if plugin.manifest.kind == expected_kind => {}
            Some(plugin) => {
                return Err(error_value(
                    "plugin_kind_mismatch",
                    &format!(
                        "plugin `{id}` is a {} but {expected_kind} was requested",
                        plugin.manifest.kind
                    ),
                ))
            }
            None => {
                return Err(error_value(
                    "plugin_not_found",
                    &format!("plugin `{id}` is not installed"),
                ))
            }
        }
    }
    Ok(())
}

/// Maximum outputs one version-2 MCP conversion job may request.
const MAX_V2_JOB_OUTPUTS: usize = 32;

/// Validates a version-2 multi-output job request (`outputs` plus optional
/// `sources` languages) before any job is queued. Version-1 plugin hooks and
/// `source_language` are rejected: v2 jobs run through
/// `convert_module_for_conversion_spec`, which has no plugin dispatch yet.
fn v2_job_request(arguments: &serde_json::Value) -> Result<V2JobRequest, serde_json::Value> {
    for hook in [
        "source_language",
        "frontend_plugin",
        "backend_plugin",
        "dependency_plugin",
        "validator_plugin",
    ] {
        if arguments.get(hook).is_some_and(|value| !value.is_null()) {
            return Err(error_value(
                "unsupported_job",
                &format!(
                    "version-2 multi-output jobs do not accept `{hook}` (the version-1 plugin hooks); start a version-1 module job or use the CLI `--spec` form for plugin dispatch"
                ),
            ));
        }
    }
    let items = arguments
        .get("outputs")
        .and_then(|value| value.as_array())
        .ok_or_else(|| {
            error_value(
                "invalid_arguments",
                "outputs must be an array of output objects",
            )
        })?;
    if items.is_empty() || items.len() > MAX_V2_JOB_OUTPUTS {
        return Err(error_value(
            "invalid_arguments",
            &format!(
                "outputs must declare between 1 and {MAX_V2_JOB_OUTPUTS} entries, found {}",
                items.len()
            ),
        ));
    }
    let mut outputs = Vec::with_capacity(items.len());
    let mut seen_ids = BTreeSet::new();
    let mut seen_directories = BTreeSet::new();
    for item in items {
        let object = item
            .as_object()
            .ok_or_else(|| error_value("invalid_arguments", "each output must be an object"))?;
        for key in object.keys() {
            if !matches!(key.as_str(), "id" | "language" | "framework" | "directory") {
                return Err(error_value(
                    "invalid_arguments",
                    &format!(
                        "unknown output field `{key}`; expected id, language, framework, directory"
                    ),
                ));
            }
        }
        let required = |name: &str| -> Result<String, serde_json::Value> {
            let value = object
                .get(name)
                .and_then(|value| value.as_str())
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    error_value(
                        "invalid_arguments",
                        &format!("output field `{name}` is required as a non-empty string"),
                    )
                })?;
            Ok(value.to_string())
        };
        let id = required("id")?;
        let language = required("language")?;
        let directory = required("directory")?;
        let framework = match object.get("framework") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(value)) if !value.trim().is_empty() => {
                Some(value.clone())
            }
            Some(_) => {
                return Err(error_value(
                    "invalid_arguments",
                    "output field `framework` must be a non-empty string when present",
                ))
            }
        };
        if framework
            .as_deref()
            .is_some_and(|framework| framework.starts_with("plugin:"))
        {
            return Err(error_value(
                "unsupported_job",
                "version-2 multi-output jobs do not dispatch plugin backends yet; use a built-in module target",
            ));
        }
        if id.len() > 64
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(error_value(
                "invalid_arguments",
                &format!("output id `{id}` is invalid; use 1-64 letters, digits, '-', '_' or '.'"),
            ));
        }
        if !universal_core::is_safe_relative_path(&directory) {
            return Err(error_value(
                "invalid_arguments",
                &format!(
                    "output directory `{directory}` must be a safe relative path without absolute prefixes, traversal, or backslashes"
                ),
            ));
        }
        if !seen_ids.insert(id.clone()) {
            return Err(error_value(
                "invalid_arguments",
                &format!("duplicate output id `{id}`"),
            ));
        }
        if !seen_directories.insert(directory.to_ascii_lowercase()) {
            return Err(error_value(
                "invalid_arguments",
                &format!("duplicate output directory `{directory}` (case-insensitive)"),
            ));
        }
        outputs.push(universal_config::OutputSpec {
            id,
            language,
            framework,
            platform: None,
            profile: None,
            directory,
            options: BTreeMap::new(),
        });
    }
    let mut sources = Vec::new();
    match arguments.get("sources") {
        None | Some(serde_json::Value::Null) => {}
        Some(serde_json::Value::Array(values)) => {
            if values.is_empty() {
                return Err(error_value(
                    "invalid_arguments",
                    "sources must be a non-empty array when present",
                ));
            }
            for value in values {
                let language =
                    value
                        .as_str()
                        .filter(|v| !v.trim().is_empty())
                        .ok_or_else(|| {
                            error_value(
                                "invalid_arguments",
                                "each source language must be a non-empty string",
                            )
                        })?;
                let canonical = universal_project::canonical_language_id(language)
                    .ok_or_else(|| {
                        error_value(
                            "invalid_arguments",
                            &format!("unknown source language `{language}`"),
                        )
                    })?
                    .to_string();
                if !sources.contains(&canonical) {
                    sources.push(canonical);
                }
            }
        }
        Some(_) => {
            return Err(error_value(
                "invalid_arguments",
                "sources must be an array of language ID strings",
            ))
        }
    }
    Ok(V2JobRequest { outputs, sources })
}

/// A validated version-2 multi-output job request. Kept in process memory
/// only (like the raw v1 spec TOML) so persisted job records never leak it.
#[derive(Clone, Debug)]
struct V2JobRequest {
    outputs: Vec<universal_config::OutputSpec>,
    sources: Vec<String>,
}

struct McpJob {
    id: String,
    task_id: Option<String>,
    plan_id: Option<String>,
    spec_toml: String,
    plugin_options: ConversionPluginOptions,
    v2_request: Option<V2JobRequest>,
    workspace: PathBuf,
    owner_process_id: u32,
    source: PathBuf,
    destination: PathBuf,
    status: String,
    phase: String,
    progress: u8,
    created_at_unix_ms: u64,
    started_at_unix_ms: Option<u64>,
    completed_at_unix_ms: Option<u64>,
    source_fingerprint: Option<String>,
    cancel_requested: Arc<AtomicBool>,
    result: Option<serde_json::Value>,
    error: Option<serde_json::Value>,
    persistence_error: Option<String>,
}

impl McpJob {
    fn status_value(&self) -> Result<serde_json::Value, String> {
        let duration_ms = match self.started_at_unix_ms {
            Some(started) => {
                let end = match self.completed_at_unix_ms {
                    Some(completed) => completed,
                    None => unix_time_ms()?,
                };
                Some(end.saturating_sub(started))
            }
            None => None,
        };
        Ok(serde_json::json!({
            "job_id": self.id,
            "task_id": self.task_id,
            "plan_id": self.plan_id,
            "owner_process_id": self.owner_process_id,
            "source": self.source.to_string_lossy(),
            "destination": self.destination.to_string_lossy(),
            "status": self.status,
            "phase": self.phase,
            "progress_percent": self.progress,
            "created_at_unix_ms": self.created_at_unix_ms,
            "started_at_unix_ms": self.started_at_unix_ms,
            "completed_at_unix_ms": self.completed_at_unix_ms,
            "duration_ms": duration_ms,
            "source_fingerprint": self.source_fingerprint,
            "cancellation_requested": self.cancel_requested.load(Ordering::Acquire),
            "result_available": self.result.is_some(),
            "result": self.result,
            "error": self.error,
            "persistence_error": self.persistence_error
        }))
    }

    fn is_terminal(&self) -> bool {
        matches!(
            self.status.as_str(),
            "cancelled" | "succeeded" | "failed" | "recovered"
        )
    }
}

type McpJobRegistry = Arc<Mutex<BTreeMap<String, McpJob>>>;

struct ActiveMcpJobGuard {
    active_jobs: Arc<AtomicUsize>,
    registry: McpJobRegistry,
    job_id: String,
    completion: Option<tokio::sync::oneshot::Sender<JobCompletion>>,
}

#[derive(Debug, Clone)]
struct JobCompletion {
    status: String,
    result: Option<serde_json::Value>,
    error: Option<serde_json::Value>,
}

#[derive(Debug, Clone)]
struct JobProgressUpdate {
    progress: f64,
    message: String,
}

#[derive(Default)]
struct StartConversionOptions {
    progress: Option<tokio::sync::mpsc::UnboundedSender<JobProgressUpdate>>,
    completion: Option<tokio::sync::oneshot::Sender<JobCompletion>>,
    task_id: Option<String>,
}

const CONVERSION_INPUT_KEY: &str = "conversion-parameters";
const CONVERSION_REQUEST_STATE_PREFIX: &str = "universal-conversion-v1:";

fn conversion_request_state(source: Option<&str>) -> String {
    format!(
        "{CONVERSION_REQUEST_STATE_PREFIX}{}",
        source.unwrap_or_default()
    )
}

fn source_from_request_state(state: Option<&str>) -> Option<String> {
    state
        .and_then(|state| state.strip_prefix(CONVERSION_REQUEST_STATE_PREFIX))
        .filter(|source| !source.is_empty())
        .map(str::to_string)
}

fn conversion_spec_for_target(target: &str) -> Result<String, String> {
    let mut targets = String::new();
    match target {
        "python-pydantic" => {
            targets.push_str("[targets.backend]\nlanguage = \"python\"\nframework = \"pydantic\"\nplatform = \"server\"\n");
        }
        "rust-struct" => {
            targets.push_str("[targets.backend]\nlanguage = \"rust\"\nplatform = \"library\"\n");
        }
        "both" => {
            targets.push_str("[targets.backend]\nlanguage = \"python\"\nframework = \"pydantic\"\nplatform = \"server\"\n\n[targets.shared]\nlanguage = \"rust\"\nplatform = \"library\"\n");
        }
        other => {
            return Err(format!(
                "conversion target `{other}` must be python-pydantic, rust-struct, or both"
            ))
        }
    }
    Ok(format!(
        "schema_version = 1\n\n[project]\nname = \"mcp-elicited-conversion\"\nmode = \"convert\"\n\n{targets}\n[output]\nstrategy = \"new-directory\"\n"
    ))
}

struct McpJobExecution {
    registry: McpJobRegistry,
    active_jobs: Arc<AtomicUsize>,
    id: String,
    workspace: PathBuf,
    plugin_options: ConversionPluginOptions,
    conversion_spec: Option<universal_config::ConversionSpec>,
}

/// Everything the shared queueing tail needs for one validated job, whether
/// it came from the version-1 spec form or the version-2 multi-output form.
struct QueuedConversionJob {
    source: PathBuf,
    destination: PathBuf,
    spec_toml: String,
    plugin_options: ConversionPluginOptions,
    v2_request: Option<V2JobRequest>,
    spec: Option<universal_core::ArchitectureSpec>,
    conversion_spec: Option<universal_config::ConversionSpec>,
}

impl Drop for ActiveMcpJobGuard {
    fn drop(&mut self) {
        let completed_at = match unix_time_ms() {
            Ok(time) => Some(time),
            Err(error) => {
                eprintln!(
                    "failed to timestamp MCP job {} termination: {error}",
                    self.job_id
                );
                None
            }
        };
        update_mcp_job(&self.registry, &self.job_id, |job| {
            if !job.is_terminal() {
                job.status = "failed".to_string();
                job.phase = "complete".to_string();
                job.completed_at_unix_ms = completed_at;
                job.error = Some(error_value(
                    "job_worker_terminated",
                    "conversion job terminated before recording a final state",
                ));
            }
        });
        if let Some(sender) = self.completion.take() {
            let completion = match self.registry.lock() {
                Ok(jobs) => jobs.get(&self.job_id).map(|job| JobCompletion {
                    status: job.status.clone(),
                    result: job.result.clone(),
                    error: job.error.clone(),
                }),
                Err(_) => None,
            };
            let _ = sender.send(completion.unwrap_or_else(|| JobCompletion {
                status: "failed".to_string(),
                result: None,
                error: Some(error_value(
                    "job_registry_failed",
                    "MCP job registry lock was poisoned",
                )),
            }));
        }
        self.active_jobs.fetch_sub(1, Ordering::AcqRel);
    }
}

fn unix_time_ms() -> Result<u64, String> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
        .map_err(|error| error.to_string())
}

fn complete_mcp_job(
    registry: &McpJobRegistry,
    id: &str,
    status: &str,
    result: Option<serde_json::Value>,
    error: Option<serde_json::Value>,
) {
    let completed_at = match unix_time_ms() {
        Ok(time) => Some(time),
        Err(time_error) => {
            eprintln!("failed to timestamp MCP job {id} completion: {time_error}");
            None
        }
    };
    update_mcp_job(registry, id, |job| {
        job.status = status.to_string();
        job.phase = "complete".to_string();
        if status == "succeeded" {
            job.progress = 100;
        }
        job.completed_at_unix_ms = completed_at;
        job.result = result;
        job.error = error;
    });
}

fn mcp_job_error(code: &str, message: &str) -> serde_json::Value {
    const MAX_ERROR_BYTES: usize = 16 * 1024;
    if message.len() <= MAX_ERROR_BYTES {
        return error_value(code, message);
    }
    let mut end = MAX_ERROR_BYTES;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    error_value(code, &format!("{}...[truncated]", &message[..end]))
}

fn mcp_job_cache_cancelled(workspace: &Path, id: &str) -> bool {
    let root = match workspace_storage_root("jobs-v1", workspace) {
        Ok(root) => root,
        Err(error) => {
            eprintln!("MCP job {id} cannot check cancellation state: {error}");
            return true;
        }
    };
    if root.join(format!("{id}.cancel")).exists() {
        return true;
    }
    let path = root.join(format!("{id}.json"));
    match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<serde_json::Value>(&bytes) {
            Ok(job) => job["status"].as_str() == Some("cancelling"),
            Err(error) => {
                eprintln!("MCP job {id} cancellation record is malformed: {error}");
                true
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            eprintln!("MCP job {id} cannot read cancellation state: {error}");
            true
        }
    }
}

// Audited FFI: see docs/implementation/BUILD_PLAN.md (unsafe audit).
#[allow(unsafe_code)]
#[cfg(unix)]
fn process_is_alive(process_id: u32) -> bool {
    if process_id == 0 || process_id > i32::MAX as u32 {
        return false;
    }
    unsafe extern "C" {
        fn kill(process_id: i32, signal: i32) -> i32;
    }
    let result = unsafe { kill(process_id as i32, 0) };
    result == 0 || std::io::Error::last_os_error().kind() == std::io::ErrorKind::PermissionDenied
}

// Audited FFI: see docs/implementation/BUILD_PLAN.md (unsafe audit).
#[allow(unsafe_code)]
#[cfg(windows)]
fn process_is_alive(process_id: u32) -> bool {
    use std::ffi::c_void;

    #[link(name = "Kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit_handle: i32, process_id: u32) -> *mut c_void;
        fn GetExitCodeProcess(process: *mut c_void, exit_code: *mut u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn GetLastError() -> u32;
    }

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const ERROR_ACCESS_DENIED: u32 = 5;
    const STILL_ACTIVE: u32 = 259;
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
    if process.is_null() {
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    let mut exit_code = 0;
    let succeeded = unsafe { GetExitCodeProcess(process, &mut exit_code) };
    unsafe {
        CloseHandle(process);
    }
    succeeded != 0 && exit_code == STILL_ACTIVE
}

fn request_mcp_job_cancellation(workspace: &Path, id: &str) -> Result<(), String> {
    let root = workspace_storage_root("jobs-v1", workspace)?;
    let path = root.join(format!("{id}.cancel"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&path) {
        Ok(mut file) => file
            .write_all(b"cancel\n")
            .and_then(|()| file.sync_all())
            .map_err(|error| format!("could not persist job cancellation request: {error}")),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(format!("could not request job cancellation: {error}")),
    }
}

fn send_job_progress(
    sender: &Option<tokio::sync::mpsc::UnboundedSender<JobProgressUpdate>>,
    progress: f64,
    message: &str,
) {
    if let Some(sender) = sender {
        let _ = sender.send(JobProgressUpdate {
            progress,
            message: message.to_string(),
        });
    }
}

fn run_conversion_job(
    execution: McpJobExecution,
    source: PathBuf,
    spec: Option<universal_core::ArchitectureSpec>,
    destination: PathBuf,
    cancel_requested: Arc<AtomicBool>,
    progress: Option<tokio::sync::mpsc::UnboundedSender<JobProgressUpdate>>,
    completion: Option<tokio::sync::oneshot::Sender<JobCompletion>>,
) {
    let McpJobExecution {
        registry,
        active_jobs,
        id,
        workspace,
        plugin_options,
        conversion_spec,
    } = execution;
    let _active_guard = ActiveMcpJobGuard {
        active_jobs,
        registry: registry.clone(),
        job_id: id.clone(),
        completion,
    };
    send_job_progress(&progress, 5.0, "job started");
    let started_at = match unix_time_ms() {
        Ok(time) => time,
        Err(error) => {
            complete_mcp_job(
                &registry,
                &id,
                "failed",
                None,
                Some(mcp_job_error("clock_unavailable", &error)),
            );
            return;
        }
    };
    update_mcp_job(&registry, &id, |job| {
        if job.status == "queued" {
            job.status = "running".to_string();
        }
        job.phase = "planning".to_string();
        job.progress = 5;
        job.started_at_unix_ms = Some(started_at);
    });
    if cancel_requested.load(Ordering::Acquire) || mcp_job_cache_cancelled(&workspace, &id) {
        complete_mcp_job(
            &registry,
            &id,
            "cancelled",
            None,
            Some(mcp_job_error(
                "cancelled",
                "job was cancelled before planning",
            )),
        );
        return;
    }
    // Version-2 jobs have no version-1 plan: capture the source fingerprint
    // before conversion and let the conversion service publish atomically.
    // Cancellation is honored at the same safe pre-conversion boundaries.
    let (plan_id, plan_fingerprint) = if let Some(v2) = &conversion_spec {
        let _ = v2;
        match file_fingerprint(&source) {
            Ok(fingerprint) => (None, fingerprint),
            Err(error) => {
                complete_mcp_job(
                    &registry,
                    &id,
                    "failed",
                    None,
                    Some(mcp_job_error(
                        "source_fingerprint_failed",
                        &error.to_string(),
                    )),
                );
                return;
            }
        }
    } else {
        let spec_ref = spec.as_ref().expect("version-1 job carries its spec");
        let plan = match UniversalApplication.create_plan(&source, spec_ref) {
            Ok(plan) => plan,
            Err(error) => {
                complete_mcp_job(
                    &registry,
                    &id,
                    "failed",
                    None,
                    Some(mcp_job_error("plan_failed", &error.to_string())),
                );
                return;
            }
        };
        if cancel_requested.load(Ordering::Acquire) || mcp_job_cache_cancelled(&workspace, &id) {
            complete_mcp_job(
                &registry,
                &id,
                "cancelled",
                None,
                Some(mcp_job_error(
                    "cancelled",
                    "job was cancelled after planning",
                )),
            );
            return;
        }
        match file_fingerprint(&source) {
            Ok(current_fingerprint) if current_fingerprint == plan.data.source_fingerprint => {}
            Ok(_) => {
                complete_mcp_job(
                    &registry,
                    &id,
                    "failed",
                    None,
                    Some(mcp_job_error(
                        "source_changed",
                        "source changed after planning; start a new job to use the updated source",
                    )),
                );
                return;
            }
            Err(error) => {
                complete_mcp_job(
                    &registry,
                    &id,
                    "failed",
                    None,
                    Some(mcp_job_error(
                        "source_fingerprint_failed",
                        &error.to_string(),
                    )),
                );
                return;
            }
        }
        (
            Some(plan.data.plan_id.clone()),
            plan.data.source_fingerprint.clone(),
        )
    };
    update_mcp_job(&registry, &id, |job| {
        job.plan_id = plan_id.clone();
        job.source_fingerprint = Some(plan_fingerprint.clone());
        if !job.cancel_requested.load(Ordering::Acquire) {
            job.status = "running".to_string();
            job.phase = "conversion".to_string();
            job.progress = 30;
        }
    });
    send_job_progress(&progress, 30.0, "plan created; converting source");
    if cancel_requested.load(Ordering::Acquire) || mcp_job_cache_cancelled(&workspace, &id) {
        complete_mcp_job(
            &registry,
            &id,
            "cancelled",
            None,
            Some(mcp_job_error(
                "cancelled",
                "job was cancelled before conversion",
            )),
        );
        return;
    }

    let publish_registry = registry.clone();
    let publish_id = id.clone();
    let publish_progress = progress.clone();
    // Only present for version-1 jobs; version-2 jobs dispatch above.
    let spec_ref = spec.as_ref();
    let conversion: Result<serde_json::Value, universal_application::ApplicationError> =
        if let Some(v2) = &conversion_spec {
            UniversalApplication
                .convert_module_for_conversion_spec(&source, v2, &destination)
                .map(|result| {
                    let data = result.data;
                    serde_json::json!({
                        "ok": result.ok,
                        "status": result.status,
                        "schema_version": data.schema_version,
                        "conversion": "v2-multi-output",
                        "outputs": v2.outputs.iter().map(|output| serde_json::json!({
                            "id": output.id,
                            "language": output.language,
                            "framework": output.framework,
                            "directory": output.directory
                        })).collect::<Vec<_>>(),
                        "destination": data.destination,
                        "source_fingerprint": data.source_fingerprint,
                        "config_fingerprint": data.config_fingerprint,
                        "output_fingerprint": data.output_fingerprint,
                        "target": data.target,
                        "declaration_count": data.declaration_count,
                        "files": data.files,
                        "ir_cache_status": data.ir_cache_status,
                        "output_cache_status": data.output_cache_status,
                        "output_cache_files": data.output_cache_files,
                        "build_status": data.build_status,
                        "test_status": data.test_status,
                        "diagnostics": result.diagnostics,
                        "next_actions": result.next_actions
                    })
                })
        } else if universal_application::is_module_spec(
            spec_ref.expect("version-1 job carries its spec"),
        ) {
            // Plugin handles live only in this worker thread: they are created
            // here, used here, and dropped here. IDs were validated before the
            // job was created, but the workspace can change in between, so a
            // dispatch failure fails the job with a structured error.
            let frontend: Option<Box<dyn universal_application::ExternalFrontend>> = match (
                &plugin_options.source_language,
                &plugin_options.frontend_plugin,
            ) {
                (_, Some(plugin_id)) => match dynamic_frontend(plugin_id) {
                    Ok(frontend) => Some(Box::new(frontend)),
                    Err(error) => {
                        complete_mcp_job(
                            &registry,
                            &id,
                            "failed",
                            None,
                            Some(mcp_job_error("plugin_dispatch_failed", &error)),
                        );
                        return;
                    }
                },
                (Some(language), None) => Some(Box::new(SourceLanguageFrontend::new(*language))),
                (None, None) => None,
            };
            let resolver = match &plugin_options.dependency_plugin {
                Some(plugin_id) => match dynamic_dependency_resolver(plugin_id) {
                    Ok(resolver) => Some(resolver),
                    Err(error) => {
                        complete_mcp_job(
                            &registry,
                            &id,
                            "failed",
                            None,
                            Some(mcp_job_error("plugin_dispatch_failed", &error)),
                        );
                        return;
                    }
                },
                None => None,
            };
            let validator = match &plugin_options.validator_plugin {
                Some(plugin_id) => match dynamic_validator(plugin_id) {
                    Ok(validator) => Some(validator),
                    Err(error) => {
                        complete_mcp_job(
                            &registry,
                            &id,
                            "failed",
                            None,
                            Some(mcp_job_error("plugin_dispatch_failed", &error)),
                        );
                        return;
                    }
                },
                None => None,
            };
            let backend = match &plugin_options.backend_plugin {
                Some(plugin_id) => match dynamic_backend(plugin_id) {
                    Ok(backend) => Some(backend),
                    Err(error) => {
                        complete_mcp_job(
                            &registry,
                            &id,
                            "failed",
                            None,
                            Some(mcp_job_error("plugin_dispatch_failed", &error)),
                        );
                        return;
                    }
                },
                None => None,
            };
            let plugins = universal_application::ModulePluginSet {
                frontend: frontend.as_deref(),
                backend: backend
                    .as_ref()
                    .map(|backend| backend as &dyn universal_application::ExternalBackend),
                dependency_resolver: resolver.as_ref().map(|resolver| {
                    resolver as &dyn universal_application::ExternalDependencyResolver
                }),
                validator: validator
                    .as_ref()
                    .map(|validator| validator as &dyn universal_application::ExternalValidator),
                bundle_identity: universal_application::PluginBundleIdentity {
                    dependency_resolver: resolver
                        .as_ref()
                        .map(|resolver| resolver.bundle_digest.as_str()),
                    validator: validator
                        .as_ref()
                        .map(|validator| validator.bundle_digest.as_str()),
                },
            };
            UniversalApplication
                .convert_typescript_module_for_spec_cancellable_with_fingerprint_and_plugins(
                    &source,
                    spec_ref.expect("version-1 job carries its spec"),
                    &destination,
                    &plan_fingerprint,
                    plugins,
                    || {
                        cancel_requested.load(Ordering::Acquire)
                            || mcp_job_cache_cancelled(&workspace, &publish_id)
                    },
                    || {
                        update_mcp_job(&publish_registry, &publish_id, |job| {
                            job.phase = "publishing".to_string();
                            job.progress = 90;
                        });
                        send_job_progress(&publish_progress, 90.0, "publishing staged output");
                    },
                )
                .map(|result| {
                    let data = result.data;
                    serde_json::json!({
                        "ok": result.ok,
                        "status": result.status,
                        "schema_version": data.schema_version,
                        "destination": data.destination,
                        "source_fingerprint": data.source_fingerprint,
                        "config_fingerprint": data.config_fingerprint,
                        "output_fingerprint": data.output_fingerprint,
                        "target": data.target,
                        "dto_count": data.declaration_count,
                        "files": data.files,
                        "ir_cache_status": data.ir_cache_status,
                        "output_cache_status": data.output_cache_status,
                        "output_cache_files": data.output_cache_files,
                        "build_status": data.build_status,
                        "test_status": data.test_status,
                        "diagnostics": result.diagnostics,
                        "next_actions": result.next_actions
                    })
                })
        } else {
            UniversalApplication
                .convert_typescript_dtos_for_spec_cancellable_with_fingerprint(
                    &source,
                    spec_ref.expect("version-1 job carries its spec"),
                    &destination,
                    &plan_fingerprint,
                    || {
                        cancel_requested.load(Ordering::Acquire)
                            || mcp_job_cache_cancelled(&workspace, &publish_id)
                    },
                    || {
                        update_mcp_job(&publish_registry, &publish_id, |job| {
                            job.phase = "publishing".to_string();
                            job.progress = 90;
                        });
                        send_job_progress(&publish_progress, 90.0, "publishing staged output");
                    },
                )
                .map(|result| {
                    let data = result.data;
                    serde_json::json!({
                        "ok": result.ok,
                        "status": result.status,
                        "schema_version": data.schema_version,
                        "destination": data.destination,
                        "source_fingerprint": data.source_fingerprint,
                        "config_fingerprint": data.config_fingerprint,
                        "output_fingerprint": data.output_fingerprint,
                        "target": data.target,
                        "dto_count": data.dtos.len(),
                        "files": data.files,
                        "parse_cache_status": data.parse_cache_status,
                        "generation_cache_status": data.generation_cache_status,
                        "build_status": data.build_status,
                        "test_status": data.test_status,
                        "diagnostics": result.diagnostics,
                        "next_actions": result.next_actions
                    })
                })
        };
    match conversion {
        Ok(summary) => {
            send_job_progress(&progress, 100.0, "conversion complete");
            complete_mcp_job(&registry, &id, "succeeded", Some(summary), None);
        }
        Err(universal_application::ApplicationError::Cancelled) => complete_mcp_job(
            &registry,
            &id,
            "cancelled",
            None,
            Some(mcp_job_error(
                "cancelled",
                "job was cancelled at a safe pre-publish boundary",
            )),
        ),
        Err(universal_application::ApplicationError::SourceChanged) => complete_mcp_job(
            &registry,
            &id,
            "failed",
            None,
            Some(mcp_job_error(
                "source_changed",
                "source changed during conversion; start a new job with the updated source",
            )),
        ),
        Err(error) => complete_mcp_job(
            &registry,
            &id,
            "failed",
            None,
            Some(mcp_job_error("conversion_failed", &error.to_string())),
        ),
    }
}

fn read_persisted_mcp_job(workspace: &Path, id: &str) -> Result<Option<serde_json::Value>, String> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Ok(None);
    }
    let root = workspace_storage_root("jobs-v1", workspace)?;
    let canonical_root = root
        .canonicalize()
        .map_err(|error| format!("job storage is unavailable: {error}"))?;
    let path = root.join(format!("{id}.json"));
    let canonical_path = match path.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("job record is unavailable: {error}")),
    };
    if !canonical_path.starts_with(&canonical_root) {
        return Err("job record resolves outside its workspace state".to_string());
    }
    let bytes = std::fs::read(canonical_path)
        .map_err(|error| format!("could not read job record: {error}"))?;
    let value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("job record is malformed: {error}"))?;
    Ok(Some(value))
}

fn persist_mcp_job(job: &McpJob) -> Result<(), String> {
    let root = workspace_storage_root("jobs-v1", &job.workspace)?;
    let value = job.status_value()?;
    let bytes = serde_json::to_vec_pretty(&value).map_err(|error| error.to_string())?;
    let path = root.join(format!("{}.json", job.id));
    write_private_file(&path, &bytes).map_err(|error| {
        format!(
            "could not persist job {} in workspace state: {error}",
            job.id
        )
    })
}

fn prune_persisted_mcp_jobs(workspace: &Path) -> Result<(), String> {
    let root = workspace_storage_root("jobs-v1", workspace)?;
    let mut records = Vec::new();
    let entries =
        std::fs::read_dir(&root).map_err(|error| format!("could not read job storage: {error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("could not read job storage entry: {error}"))?;
        if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let path = entry
            .path()
            .canonicalize()
            .map_err(|error| format!("could not resolve persisted job record: {error}"))?;
        if !path.starts_with(&root) {
            return Err("persisted job record resolves outside its workspace state".to_string());
        }
        let bytes = std::fs::read(&path)
            .map_err(|error| format!("could not read persisted job record: {error}"))?;
        let job: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("persisted job record is malformed: {error}"))?;
        let id = job["job_id"]
            .as_str()
            .filter(|id| valid_persisted_job_id(id))
            .ok_or_else(|| "persisted job record has an invalid ID".to_string())?;
        records.push((
            id.to_string(),
            job["status"].as_str().unwrap_or("unknown").to_string(),
            job["created_at_unix_ms"].as_u64().unwrap_or_default(),
            path,
        ));
    }

    while records.len() >= MAX_MCP_JOBS {
        let oldest_terminal = records
            .iter()
            .enumerate()
            .filter(|(_, (_, status, _, _))| {
                matches!(
                    status.as_str(),
                    "succeeded" | "failed" | "cancelled" | "recovered"
                )
            })
            .min_by_key(|(_, (_, _, created, _))| *created)
            .map(|(index, _)| index);
        let Some(index) = oldest_terminal else {
            return Err("workspace job storage is full of active jobs".to_string());
        };
        let (id, _, _, path) = records.remove(index);
        std::fs::remove_file(path)
            .map_err(|error| format!("could not remove expired job {id}: {error}"))?;
        let cancel_path = root.join(format!("{id}.cancel"));
        match std::fs::remove_file(cancel_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "could not remove cancellation marker for {id}: {error}"
                ))
            }
        }
    }
    Ok(())
}

fn update_mcp_job(registry: &McpJobRegistry, id: &str, update: impl FnOnce(&mut McpJob)) {
    match registry.lock() {
        Ok(mut jobs) => {
            if let Some(job) = jobs.get_mut(id) {
                update(job);
                job.persistence_error = None;
                if let Err(error) = persist_mcp_job(job) {
                    eprintln!("MCP job {id} persistence failed: {error}");
                    job.persistence_error = Some(error);
                }
            } else {
                eprintln!("MCP job registry lost active job {id}");
            }
        }
        Err(_) => eprintln!("MCP job registry lock was poisoned while updating {id}"),
    }
}

fn recover_persisted_mcp_jobs(workspace: &Path) -> Result<(), String> {
    let root = workspace_storage_root("jobs-v1", workspace)?;
    let entries =
        std::fs::read_dir(&root).map_err(|error| format!("could not read job storage: {error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("could not read job storage entry: {error}"))?;
        if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let path = entry.path();
        let canonical_path = path
            .canonicalize()
            .map_err(|error| format!("could not resolve persisted job record: {error}"))?;
        if !canonical_path.starts_with(&root) {
            return Err("persisted job record resolves outside its workspace state".to_string());
        }
        let bytes = std::fs::read(&canonical_path)
            .map_err(|error| format!("could not read persisted job record: {error}"))?;
        let mut job: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("persisted job record is malformed: {error}"))?;
        if !matches!(
            job["status"].as_str(),
            Some("queued" | "running" | "cancelling")
        ) {
            continue;
        }
        if job["owner_process_id"]
            .as_u64()
            .and_then(|process_id| u32::try_from(process_id).ok())
            .is_some_and(process_is_alive)
        {
            continue;
        }
        let now = unix_time_ms()?;
        job["status"] = serde_json::json!("recovered");
        job["phase"] = serde_json::json!("complete");
        job["completed_at_unix_ms"] = serde_json::json!(now);
        job["cancellation_requested"] = serde_json::json!(false);
        job["result"] = serde_json::Value::Null;
        job["result_available"] = serde_json::json!(false);
        job["error"] = error_value(
            "server_restarted",
            "the MCP server restarted before this job reached a final state; review the destination before retrying",
        );
        let bytes = serde_json::to_vec_pretty(&job).map_err(|error| error.to_string())?;
        write_private_file(&canonical_path, &bytes)
            .map_err(|error| format!("could not recover persisted job record: {error}"))?;
    }
    Ok(())
}

fn find_persisted_job_by_task_id(
    workspace: &Path,
    task_id: &str,
) -> Result<Option<serde_json::Value>, String> {
    let root = workspace_storage_root("jobs-v1", workspace)?;
    let entries =
        std::fs::read_dir(&root).map_err(|error| format!("could not read job storage: {error}"))?;
    for entry in entries.take(MAX_MCP_JOBS * 4) {
        let entry = entry.map_err(|error| format!("could not read job storage entry: {error}"))?;
        if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let bytes = match std::fs::read(entry.path()) {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };
        let job: serde_json::Value = match serde_json::from_slice(&bytes) {
            Ok(job) => job,
            Err(_) => continue,
        };
        if job["task_id"].as_str() == Some(task_id) {
            return Ok(Some(job));
        }
    }
    Ok(None)
}

fn spawn_progress_forwarder(
    peer: rmcp::service::Peer<rmcp::RoleServer>,
    token: ProgressToken,
) -> tokio::sync::mpsc::UnboundedSender<JobProgressUpdate> {
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<JobProgressUpdate>();
    tokio::spawn(async move {
        while let Some(update) = receiver.recv().await {
            let notification = ProgressNotificationParam::new(token.clone(), update.progress)
                .with_total(100.0)
                .with_message(update.message);
            if peer.notify_progress(notification).await.is_err() {
                break;
            }
        }
    });
    sender
}

fn task_call_tool_result(completion: JobCompletion) -> Result<CallToolResult, TaskExit> {
    match completion.status.as_str() {
        "succeeded" => {
            let summary = completion.result.unwrap_or(serde_json::Value::Null);
            let text = serde_json::to_string_pretty(&summary).unwrap_or_default();
            decode_mcp_model::<CallToolResult>(
                serde_json::json!({
                    "content":[{"type":"text","text":text}],
                    "structuredContent":summary,
                    "isError":false
                }),
                "MCP task result",
            )
            .map_err(TaskExit::Error)
        }
        "cancelled" => Err(TaskExit::Cancelled),
        _ => Err(TaskExit::Error(ErrorData::internal_error(
            completion
                .error
                .map(|error| error.to_string())
                .unwrap_or_else(|| "conversion job failed".to_string()),
            None,
        ))),
    }
}

#[derive(Clone)]
struct McpServer {
    allowed_root: PathBuf,
    jobs: McpJobRegistry,
    tasks: TaskManager,
    active_jobs: Arc<AtomicUsize>,
    allow_new_output: bool,
    authorized_output_roots: Option<Vec<PathBuf>>,
    authorization_source: &'static str,
    authorization_error: Option<String>,
}

const AUTHORIZATION_CONFIG: &str = ".universal/authorization.toml";
const MAX_AUTHORIZATION_BYTES: u64 = 64 * 1024;

/// Workspace-scoped authorization for unattended MCP automation.
///
/// The file is an explicit operator opt-in. It can grant new-output
/// conversion and restrict it to named output roots; it can never grant
/// destructive replacement, restore, toolchain installation, or command
/// execution, and the MCP client cannot approve its own destructive actions.
fn load_workspace_authorization(root: &Path) -> Result<Option<(bool, Vec<PathBuf>)>, String> {
    let path = root.join(AUTHORIZATION_CONFIG);
    if !path.exists() {
        return Ok(None);
    }
    let metadata = std::fs::symlink_metadata(&path)
        .map_err(|error| format!("workspace authorization is unavailable: {error}"))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("workspace authorization must be a regular file".to_string());
    }
    if metadata.len() > MAX_AUTHORIZATION_BYTES {
        return Err(format!(
            "workspace authorization exceeds the {MAX_AUTHORIZATION_BYTES}-byte limit"
        ));
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("workspace authorization is unreadable: {error}"))?;
    let value: toml::Value = toml::from_str(&text)
        .map_err(|error| format!("workspace authorization is invalid TOML: {error}"))?;
    let table = value
        .as_table()
        .ok_or_else(|| "workspace authorization must be a TOML table".to_string())?;
    if let Some(key) = table
        .keys()
        .find(|key| !matches!(key.as_str(), "schema_version" | "capabilities" | "output"))
    {
        return Err(format!("unknown authorization field `{key}`"));
    }
    if table
        .get("schema_version")
        .and_then(toml::Value::as_integer)
        != Some(1)
    {
        return Err("authorization schema_version must be 1".to_string());
    }
    let capabilities = table
        .get("capabilities")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| "authorization capabilities table is required".to_string())?;
    if let Some(key) = capabilities
        .keys()
        .find(|key| key.as_str() != "new_output_conversion")
    {
        return Err(format!("unknown authorization capability `{key}`"));
    }
    let convert = capabilities
        .get("new_output_conversion")
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| "capabilities.new_output_conversion must be a boolean".to_string())
        })
        .transpose()?
        .unwrap_or(false);
    let output = table
        .get("output")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| "authorization output table is required".to_string())?;
    if let Some(key) = output.keys().find(|key| key.as_str() != "allowed_roots") {
        return Err(format!("unknown authorization output field `{key}`"));
    }
    let roots = output
        .get("allowed_roots")
        .and_then(toml::Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    item.as_str()
                        .ok_or_else(|| "allowed_roots entries must be strings".to_string())
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .unwrap_or_default();
    if convert && roots.is_empty() {
        return Err("new_output_conversion requires at least one allowed output root".to_string());
    }
    let mut authorized = Vec::new();
    for relative in roots {
        let relative_path = Path::new(&relative);
        if relative_path.is_absolute()
            || relative_path
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(format!(
                "authorized output root must be a plain relative path: {relative}"
            ));
        }
        let candidate = root.join(relative_path);
        let canonical = candidate.canonicalize().map_err(|error| {
            format!("authorized output root `{relative}` is unavailable: {error}")
        })?;
        if !canonical.starts_with(root) || !canonical.is_dir() {
            return Err(format!(
                "authorized output root `{relative}` must be an existing directory inside the workspace"
            ));
        }
        authorized.push(canonical);
    }
    Ok(Some((convert, authorized)))
}

impl McpServer {
    fn new(allowed_root: PathBuf, allow_new_output: bool) -> Self {
        if let Err(error) = recover_persisted_mcp_jobs(&allowed_root) {
            eprintln!("MCP job recovery failed: {error}");
        }
        let authorization = load_workspace_authorization(&allowed_root);
        let (mut authorized_output_roots, mut authorization_source, mut authorization_error) =
            (None, "none", None);
        let mut config_convert = false;
        match authorization {
            Ok(Some((convert, roots))) => {
                config_convert = convert;
                authorized_output_roots = Some(roots);
                authorization_source = "workspace-config";
            }
            Ok(None) => {
                if allow_new_output {
                    authorization_source = "process-flag";
                }
            }
            Err(error) => {
                authorization_error = Some(error);
                authorization_source = "invalid-workspace-config";
            }
        }
        if allow_new_output && authorization_source == "none" {
            authorization_source = "process-flag";
        }
        let allow_new_output =
            authorization_error.is_none() && (allow_new_output || config_convert);
        Self {
            allowed_root,
            jobs: Arc::new(Mutex::new(BTreeMap::new())),
            tasks: TaskManager::new(),
            active_jobs: Arc::new(AtomicUsize::new(0)),
            allow_new_output,
            authorized_output_roots,
            authorization_source,
            authorization_error,
        }
    }

    fn resolve_allowed_path(&self, path: Option<&str>) -> Result<PathBuf, String> {
        let candidate = path
            .map(PathBuf::from)
            .unwrap_or_else(|| self.allowed_root.clone());
        let candidate = if candidate.is_absolute() {
            candidate
        } else {
            self.allowed_root.join(candidate)
        };
        let canonical = candidate
            .canonicalize()
            .map_err(|error| error.to_string())?;
        if !canonical.starts_with(&self.allowed_root) {
            return Err("requested path is outside the MCP startup directory".to_string());
        }
        Ok(canonical)
    }

    fn resolve_new_output_path(&self, requested_path: &str) -> Result<PathBuf, String> {
        let candidate = PathBuf::from(requested_path);
        let candidate = if candidate.is_absolute() {
            candidate
        } else {
            self.allowed_root.join(candidate)
        };
        let name = candidate
            .file_name()
            .ok_or_else(|| "output must name a new directory".to_string())?;
        let parent = candidate.parent().unwrap_or(&self.allowed_root);
        let parent = parent
            .canonicalize()
            .map_err(|error| format!("output parent must be an existing directory: {error}"))?;
        if !parent.starts_with(&self.allowed_root) {
            return Err("output path is outside the MCP startup directory".to_string());
        }
        let destination = parent.join(name);
        if destination.exists() {
            return Err("output destination already exists".to_string());
        }
        if let Some(roots) = &self.authorized_output_roots {
            if !roots.iter().any(|root| destination.starts_with(root)) {
                return Err(
                    "output path is outside the workspace-authorized output roots".to_string(),
                );
            }
        }
        Ok(destination)
    }

    fn job_value_by_task_id(&self, task_id: &str) -> Option<serde_json::Value> {
        if let Ok(jobs) = self.jobs.lock() {
            if let Some(job) = jobs
                .values()
                .find(|job| job.task_id.as_deref() == Some(task_id))
            {
                return job.status_value().ok();
            }
        }
        find_persisted_job_by_task_id(&self.allowed_root, task_id)
            .ok()
            .flatten()
    }

    fn recovered_task(&self, task_id: &str) -> Option<DetailedTask> {
        let job = self.job_value_by_task_id(task_id)?;
        let status = job["status"].as_str().unwrap_or("unknown");
        let timestamp = rmcp::task_manager::current_timestamp();
        let mut task = Task::new(
            task_id.to_string(),
            TaskStatus::Working,
            timestamp.clone(),
            timestamp,
        );
        task.status_message = job["phase"].as_str().map(|phase| format!("job {phase}"));
        let payload = match status {
            "succeeded" => TaskPayload::Completed {
                result: serde_json::from_value(job["result"].clone()).unwrap_or_default(),
            },
            "failed" | "recovered" => TaskPayload::Failed {
                error: serde_json::from_value(job["error"].clone()).unwrap_or_default(),
            },
            "cancelled" => TaskPayload::Cancelled,
            _ => TaskPayload::Working,
        };
        Some(DetailedTask::new(task, payload))
    }

    fn cancel_task_job(&self, task_id: &str) -> Result<(), String> {
        let job = self
            .job_value_by_task_id(task_id)
            .ok_or_else(|| "task is unknown or has expired".to_string())?;
        let job_id = job["job_id"]
            .as_str()
            .ok_or_else(|| "task job record has no job ID".to_string())?
            .to_string();
        let result = self.cancel_job(&serde_json::json!({"job_id": &job_id}));
        if result["ok"].as_bool() == Some(true) {
            return Ok(());
        }
        if result["code"].as_str() != Some("job_not_found") {
            return Err(result["error"]
                .as_str()
                .unwrap_or("task could not be cancelled")
                .to_string());
        }
        request_mcp_job_cancellation(&self.allowed_root, &job_id)?;
        let mut persisted = job;
        if matches!(
            persisted["status"].as_str(),
            Some("succeeded" | "failed" | "cancelled" | "recovered")
        ) {
            return Err("task has already reached a terminal state".to_string());
        }
        persisted["status"] = serde_json::json!("cancelling");
        persisted["cancellation_requested"] = serde_json::json!(true);
        let path =
            workspace_storage_root("jobs-v1", &self.allowed_root)?.join(format!("{job_id}.json"));
        let bytes = serde_json::to_vec_pretty(&persisted).map_err(|error| error.to_string())?;
        write_private_file(&path, &bytes)
    }

    fn start_conversion_job(&self, arguments: &serde_json::Value) -> serde_json::Value {
        self.start_conversion_job_with(arguments, StartConversionOptions::default())
    }

    fn start_conversion_job_with(
        &self,
        arguments: &serde_json::Value,
        options: StartConversionOptions,
    ) -> serde_json::Value {
        let StartConversionOptions {
            progress,
            completion,
            task_id,
        } = options;
        if !self.allow_new_output {
            return error_value(
                "write_disabled",
                "MCP new-output conversion is disabled; restart with --allow-new-output to enable it",
            );
        }
        if arguments
            .get("outputs")
            .is_some_and(|value| !value.is_null())
        {
            let request = match v2_job_request(arguments) {
                Ok(request) => request,
                Err(error) => return error,
            };
            return self.start_v2_conversion_job(
                arguments,
                request,
                StartConversionOptions {
                    progress,
                    completion,
                    task_id,
                },
            );
        }
        let Some(toml) = arguments.get("toml").and_then(|value| value.as_str()) else {
            return error_value("invalid_arguments", "toml is required as a string");
        };
        let spec = match validate_and_parse(toml) {
            Ok(spec) => spec,
            Err(error) => return error_value("invalid_spec", &error.to_string()),
        };
        if spec.mode != "convert" {
            return error_value(
                "unsupported_job",
                "MCP conversion jobs currently accept only supported DTO conversion specs",
            );
        }
        if let Err(error) = UniversalApplication.validate_conversion_spec(&spec) {
            return error_value("unsupported_job", &error.to_string());
        }
        let plugin_options = match conversion_plugin_options(arguments, &spec) {
            Ok(options) => options,
            Err(error) => return error,
        };
        if let Err(error) = preflight_plugin_selection(&plugin_options) {
            return error;
        }
        let source = match self
            .resolve_allowed_path(arguments.get("source").and_then(|value| value.as_str()))
        {
            Ok(path) if path.is_dir() => path,
            Ok(_) => return error_value("invalid_source", "source must be an existing directory"),
            Err(error) => return error_value("path_denied", &error),
        };
        let Some(output) = arguments.get("output").and_then(|value| value.as_str()) else {
            return error_value("invalid_arguments", "output is required as a path string");
        };
        let destination = match self.resolve_new_output_path(output) {
            Ok(path) => path,
            Err(error) if error.contains("already exists") => {
                return error_value("output_conflict", &error)
            }
            Err(error) if error.contains("outside") => return error_value("path_denied", &error),
            Err(error) => return error_value("invalid_output", &error),
        };

        self.queue_conversion_job(
            QueuedConversionJob {
                source,
                destination,
                spec_toml: toml.to_string(),
                plugin_options,
                v2_request: None,
                spec: Some(spec),
                conversion_spec: None,
            },
            StartConversionOptions {
                progress,
                completion,
                task_id,
            },
        )
    }

    /// Version-2 multi-output job: the request was already validated by
    /// [`v2_job_request`]; resolve workspace-confined paths, synthesize the
    /// version-2 conversion specification, and queue through the same tail
    /// as version-1 jobs so authorization and capacity rules are identical.
    fn start_v2_conversion_job(
        &self,
        arguments: &serde_json::Value,
        request: V2JobRequest,
        options: StartConversionOptions,
    ) -> serde_json::Value {
        let source = match self
            .resolve_allowed_path(arguments.get("source").and_then(|value| value.as_str()))
        {
            Ok(path) if path.is_dir() => path,
            Ok(_) => return error_value("invalid_source", "source must be an existing directory"),
            Err(error) => return error_value("path_denied", &error),
        };
        let Some(output) = arguments.get("output").and_then(|value| value.as_str()) else {
            return error_value("invalid_arguments", "output is required as a path string");
        };
        let destination = match self.resolve_new_output_path(output) {
            Ok(path) => path,
            Err(error) if error.contains("already exists") => {
                return error_value("output_conflict", &error)
            }
            Err(error) if error.contains("outside") => return error_value("path_denied", &error),
            Err(error) => return error_value("invalid_output", &error),
        };
        let project_name = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "mcp-v2-conversion".to_string());
        let sources = if request.sources.is_empty() {
            universal_config::SourceSelectionSpec::default()
        } else {
            universal_config::SourceSelectionSpec {
                selection: universal_config::SourceSelectionKind::Languages,
                languages: request.sources.clone(),
                components: Vec::new(),
                unsupported_policy: universal_config::UnsupportedSourcePolicy::Fail,
            }
        };
        let conversion_spec = universal_config::ConversionSpec {
            schema_version: 2,
            project_name,
            mode: "convert".to_string(),
            sources,
            conversion: universal_config::ConversionSettings {
                mode: universal_config::ConversionMode::Fanout,
                publication: universal_config::PublicationPolicy::Atomic,
            },
            outputs: request.outputs.clone(),
            output_strategy: "new-directory".to_string(),
            legacy_targets: BTreeMap::new(),
        };
        self.queue_conversion_job(
            QueuedConversionJob {
                source,
                destination,
                spec_toml: String::new(),
                plugin_options: ConversionPluginOptions::default(),
                v2_request: Some(request),
                spec: None,
                conversion_spec: Some(conversion_spec),
            },
            options,
        )
    }

    fn queue_conversion_job(
        &self,
        queued: QueuedConversionJob,
        options: StartConversionOptions,
    ) -> serde_json::Value {
        let StartConversionOptions {
            progress,
            completion,
            task_id,
        } = options;
        let QueuedConversionJob {
            source,
            destination,
            spec_toml,
            plugin_options,
            v2_request,
            spec,
            conversion_spec,
        } = queued;
        if self.active_jobs.fetch_add(1, Ordering::AcqRel) >= MAX_ACTIVE_MCP_JOBS {
            self.active_jobs.fetch_sub(1, Ordering::AcqRel);
            return error_value(
                "job_capacity",
                "the maximum number of concurrent MCP jobs is already running",
            );
        }
        if let Err(error) = prune_persisted_mcp_jobs(&self.allowed_root) {
            self.active_jobs.fetch_sub(1, Ordering::AcqRel);
            return error_value("job_storage_failed", &error);
        }
        let job_id = format!(
            "mcp-{}-{}-{}",
            std::process::id(),
            unix_time_ms().unwrap_or_default(),
            MCP_JOB_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let created_at = match unix_time_ms() {
            Ok(time) => time,
            Err(error) => {
                self.active_jobs.fetch_sub(1, Ordering::AcqRel);
                return error_value("clock_unavailable", &error);
            }
        };
        let cancel_requested = Arc::new(AtomicBool::new(false));
        let job = McpJob {
            id: job_id.clone(),
            task_id,
            plan_id: None,
            spec_toml,
            v2_request,
            plugin_options: plugin_options.clone(),
            workspace: self.allowed_root.clone(),
            owner_process_id: std::process::id(),
            source: source.clone(),
            destination: destination.clone(),
            status: "queued".to_string(),
            phase: "queued".to_string(),
            progress: 0,
            created_at_unix_ms: created_at,
            started_at_unix_ms: None,
            completed_at_unix_ms: None,
            source_fingerprint: None,
            cancel_requested: cancel_requested.clone(),
            result: None,
            error: None,
            persistence_error: None,
        };
        {
            let mut jobs = match self.jobs.lock() {
                Ok(jobs) => jobs,
                Err(_) => {
                    self.active_jobs.fetch_sub(1, Ordering::AcqRel);
                    return error_value(
                        "job_registry_failed",
                        "MCP job registry lock was poisoned",
                    );
                }
            };
            while jobs.len() >= MAX_MCP_JOBS {
                let oldest_completed = jobs
                    .iter()
                    .filter(|(_, job)| job.is_terminal())
                    .min_by_key(|(_, job)| job.created_at_unix_ms)
                    .map(|(id, _)| id.clone());
                let Some(oldest_completed) = oldest_completed else {
                    self.active_jobs.fetch_sub(1, Ordering::AcqRel);
                    return error_value(
                        "job_capacity",
                        "the MCP job registry is full of active jobs",
                    );
                };
                jobs.remove(&oldest_completed);
            }
            jobs.insert(job_id.clone(), job);
        }
        let persistence = match self.jobs.lock() {
            Ok(jobs) => jobs
                .get(&job_id)
                .ok_or_else(|| "queued job disappeared before persistence".to_string())
                .and_then(persist_mcp_job),
            Err(_) => Err("MCP job registry lock was poisoned".to_string()),
        };
        if let Err(error) = persistence {
            if let Ok(mut jobs) = self.jobs.lock() {
                jobs.remove(&job_id);
            }
            self.active_jobs.fetch_sub(1, Ordering::AcqRel);
            return error_value("job_persistence_failed", &error);
        }

        let registry = self.jobs.clone();
        let active_jobs = self.active_jobs.clone();
        let worker_workspace = self.allowed_root.clone();
        let worker_id = job_id.clone();
        let worker_cancel = cancel_requested.clone();
        let worker_destination = destination.clone();
        let destination_display = destination.to_string_lossy().to_string();
        let worker_plugins = plugin_options;
        let spawn = std::thread::Builder::new()
            .name(format!("universal-{job_id}"))
            .spawn(move || {
                run_conversion_job(
                    McpJobExecution {
                        registry,
                        active_jobs,
                        id: worker_id,
                        workspace: worker_workspace,
                        plugin_options: worker_plugins,
                        conversion_spec,
                    },
                    source,
                    spec,
                    worker_destination,
                    worker_cancel,
                    progress,
                    completion,
                );
            });
        if let Err(error) = spawn {
            self.active_jobs.fetch_sub(1, Ordering::AcqRel);
            complete_mcp_job(
                &self.jobs,
                &job_id,
                "failed",
                None,
                Some(error_value("job_spawn_failed", &error.to_string())),
            );
            return error_value("job_spawn_failed", &error.to_string());
        }
        serde_json::json!({
            "ok": true,
            "status": "started",
            "schema_version": 1,
            "job_id": job_id,
            "plan_id": null,
            "destination": destination_display
        })
    }

    fn list_jobs(&self) -> serde_json::Value {
        let jobs = match self.jobs.lock() {
            Ok(jobs) => jobs,
            Err(_) => {
                return error_value("job_registry_failed", "MCP job registry lock was poisoned")
            }
        };
        let summaries = jobs
            .values()
            .map(McpJob::status_value)
            .collect::<Result<Vec<_>, _>>();
        match summaries {
            Ok(mut summaries) => {
                let root = match workspace_storage_root("jobs-v1", &self.allowed_root) {
                    Ok(root) => root,
                    Err(error) => return error_value("job_storage_failed", &error),
                };
                let entries = match std::fs::read_dir(&root) {
                    Ok(entries) => entries,
                    Err(error) => return error_value("job_storage_failed", &error.to_string()),
                };
                for entry in entries.take(MAX_MCP_JOBS) {
                    let entry = match entry {
                        Ok(entry) => entry,
                        Err(error) => return error_value("job_storage_failed", &error.to_string()),
                    };
                    if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
                        continue;
                    }
                    let bytes = match std::fs::read(entry.path()) {
                        Ok(bytes) => bytes,
                        Err(error) => return error_value("job_storage_failed", &error.to_string()),
                    };
                    let job = match serde_json::from_slice::<serde_json::Value>(&bytes) {
                        Ok(job) => job,
                        Err(error) => return error_value("job_record_invalid", &error.to_string()),
                    };
                    let id = job["job_id"].as_str();
                    if id.is_some_and(|id| {
                        !summaries
                            .iter()
                            .any(|item| item["job_id"].as_str() == Some(id))
                    }) {
                        summaries.push(job);
                    }
                }
                summaries.sort_by(|left, right| {
                    right["created_at_unix_ms"]
                        .as_u64()
                        .cmp(&left["created_at_unix_ms"].as_u64())
                });
                serde_json::json!({
                    "ok": true,
                    "status": "listed",
                    "schema_version": 1,
                    "jobs": summaries
                })
            }
            Err(error) => error_value("job_status_failed", &error),
        }
    }

    fn get_job_status(&self, arguments: &serde_json::Value) -> serde_json::Value {
        let Some(id) = arguments.get("job_id").and_then(|value| value.as_str()) else {
            return error_value("invalid_arguments", "job_id is required as a string");
        };
        let jobs = match self.jobs.lock() {
            Ok(jobs) => jobs,
            Err(_) => {
                return error_value("job_registry_failed", "MCP job registry lock was poisoned")
            }
        };
        match jobs.get(id) {
            Some(job) => match job.status_value() {
                Ok(status) => serde_json::json!({
                    "ok": true,
                    "status": "retrieved",
                    "schema_version": 1,
                    "job": status
                }),
                Err(error) => error_value("job_status_failed", &error),
            },
            None => match read_persisted_mcp_job(&self.allowed_root, id) {
                Ok(Some(job)) => serde_json::json!({
                    "ok": true,
                    "status": "retrieved",
                    "schema_version": 1,
                    "job": job
                }),
                Ok(None) => error_value("job_not_found", "job ID is unknown or has expired"),
                Err(error) => error_value("job_storage_failed", &error),
            },
        }
    }

    fn get_job_result(&self, arguments: &serde_json::Value) -> serde_json::Value {
        let Some(id) = arguments.get("job_id").and_then(|value| value.as_str()) else {
            return error_value("invalid_arguments", "job_id is required as a string");
        };
        let jobs = match self.jobs.lock() {
            Ok(jobs) => jobs,
            Err(_) => {
                return error_value("job_registry_failed", "MCP job registry lock was poisoned")
            }
        };
        let persisted;
        let job = match jobs.get(id) {
            Some(job) => {
                return match job.status.as_str() {
                    "succeeded" => serde_json::json!({
                        "ok": true,
                        "status": "succeeded",
                        "schema_version": 1,
                        "job_id": id,
                        "result": job.result
                    }),
                    "failed" | "cancelled" | "recovered" => serde_json::json!({
                        "ok": false,
                        "status": job.status,
                        "schema_version": 1,
                        "job_id": id,
                        "error": job.error
                    }),
                    _ => error_value("job_incomplete", "job has no final result yet"),
                };
            }
            None => {
                persisted = match read_persisted_mcp_job(&self.allowed_root, id) {
                    Ok(Some(job)) => job,
                    Ok(None) => {
                        return error_value("job_not_found", "job ID is unknown or has expired")
                    }
                    Err(error) => return error_value("job_storage_failed", &error),
                };
                &persisted
            }
        };
        match job["status"].as_str().unwrap_or("unknown") {
            "succeeded" => serde_json::json!({
                "ok": true,
                "status": "succeeded",
                "schema_version": 1,
                "job_id": id,
                "result": job["result"]
            }),
            "failed" | "cancelled" | "recovered" => serde_json::json!({
                "ok": false,
                "status": job["status"],
                "schema_version": 1,
                "job_id": id,
                "error": job["error"]
            }),
            _ => error_value("job_incomplete", "job has no final result yet"),
        }
    }

    fn retry_job(&self, arguments: &serde_json::Value) -> serde_json::Value {
        let Some(id) = arguments.get("job_id").and_then(|value| value.as_str()) else {
            return error_value("invalid_arguments", "job_id is required as a string");
        };
        let (source, destination, spec_toml, plugin_options, v2_request) = match self.jobs.lock() {
            Ok(jobs) => match jobs.get(id) {
                Some(job) if job.status == "failed" && job.phase == "complete" => (
                    job.source.clone(),
                    job.destination.clone(),
                    job.spec_toml.clone(),
                    job.plugin_options.clone(),
                    job.v2_request.clone(),
                ),
                Some(_) => {
                    return error_value(
                        "job_not_retryable",
                        "only completed failed jobs may be retried",
                    )
                }
                None => return error_value("job_not_found", "job ID is unknown or has expired"),
            },
            Err(_) => {
                return error_value("job_registry_failed", "MCP job registry lock was poisoned")
            }
        };
        let mut arguments = plugin_options.to_arguments();
        arguments.insert("source".to_string(), source.to_string_lossy().into());
        arguments.insert(
            "output".to_string(),
            destination
                .strip_prefix(&self.allowed_root)
                .unwrap_or(&destination)
                .to_string_lossy()
                .into(),
        );
        if let Some(request) = v2_request {
            arguments.insert(
                "outputs".to_string(),
                serde_json::Value::Array(
                    request
                        .outputs
                        .iter()
                        .map(|output| {
                            let mut entry = serde_json::json!({
                                "id": output.id,
                                "language": output.language,
                                "directory": output.directory,
                            });
                            if let Some(framework) = &output.framework {
                                entry["framework"] = framework.clone().into();
                            }
                            entry
                        })
                        .collect(),
                ),
            );
            if !request.sources.is_empty() {
                arguments.insert(
                    "sources".to_string(),
                    serde_json::Value::Array(
                        request
                            .sources
                            .iter()
                            .map(|language| language.clone().into())
                            .collect(),
                    ),
                );
            }
        } else {
            arguments.insert("toml".to_string(), spec_toml.into());
        }
        self.start_conversion_job(&serde_json::Value::Object(arguments))
    }

    fn cancel_job(&self, arguments: &serde_json::Value) -> serde_json::Value {
        let Some(id) = arguments.get("job_id").and_then(|value| value.as_str()) else {
            return error_value("invalid_arguments", "job_id is required as a string");
        };
        let mut jobs = match self.jobs.lock() {
            Ok(jobs) => jobs,
            Err(_) => {
                return error_value("job_registry_failed", "MCP job registry lock was poisoned")
            }
        };
        let Some(job) = jobs.get_mut(id) else {
            return error_value("job_not_found", "job ID is unknown or has expired");
        };
        if job.is_terminal() {
            return error_value(
                "job_not_cancellable",
                "job has already reached a terminal state",
            );
        }
        if job.phase == "publishing" {
            return error_value(
                "job_not_cancellable",
                "job reached its atomic publish phase and can no longer be cancelled safely",
            );
        }
        if let Err(error) = request_mcp_job_cancellation(&job.workspace, id) {
            return error_value("job_persistence_failed", &error);
        }
        job.cancel_requested.store(true, Ordering::Release);
        job.status = "cancelling".to_string();
        job.persistence_error = None;
        if let Err(error) = persist_mcp_job(job) {
            job.persistence_error = Some(error.clone());
            return error_value("job_persistence_failed", &error);
        }
        serde_json::json!({
            "ok": true,
            "status": "cancelling",
            "schema_version": 1,
            "job_id": id
        })
    }

    fn cancel_active_jobs(&self) {
        match self.jobs.lock() {
            Ok(mut jobs) => {
                for job in jobs.values_mut() {
                    if !job.is_terminal() && job.phase != "publishing" {
                        if let Err(error) = request_mcp_job_cancellation(&job.workspace, &job.id) {
                            eprintln!("MCP job {} shutdown cancellation failed: {error}", job.id);
                        }
                        job.cancel_requested.store(true, Ordering::Release);
                        job.status = "cancelling".to_string();
                        job.persistence_error = None;
                        if let Err(error) = persist_mcp_job(job) {
                            job.persistence_error = Some(error.clone());
                            eprintln!(
                                "MCP job {} cancellation persistence failed: {error}",
                                job.id
                            );
                        }
                    }
                }
            }
            Err(_) => eprintln!("MCP job registry lock was poisoned during shutdown"),
        }
    }

    fn read_report(&self, requested_path: Option<&str>) -> Result<serde_json::Value, String> {
        const MAX_REPORT_FILE_BYTES: u64 = 1024 * 1024;
        const REPORT_FILES: [&str; 4] = [
            "universal.manifest.json",
            "diagnostics.json",
            "provenance.json",
            "universal-report.md",
        ];

        let output = self.resolve_allowed_path(requested_path)?;
        if !output.is_dir() {
            return Err("report path must be an existing directory".to_string());
        }
        let mut names = REPORT_FILES.to_vec();
        // Written by module conversion; optional for older output directories.
        if output.join("project-inventory.json").is_file() {
            names.push("project-inventory.json");
        }
        let max_total_bytes = names.len() as u64 * MAX_REPORT_FILE_BYTES;
        let mut total_bytes = 0u64;
        let mut artifacts = serde_json::Map::new();
        for name in names {
            let candidate = output.join(name);
            let canonical = candidate.canonicalize().map_err(|error| {
                format!("required report artifact {name} is unavailable: {error}")
            })?;
            if !canonical.starts_with(&output) {
                return Err(format!(
                    "report artifact {name} resolves outside its output directory"
                ));
            }
            let file = std::fs::File::open(&canonical)
                .map_err(|error| format!("failed to open report artifact {name}: {error}"))?;
            if !file
                .metadata()
                .map_err(|error| format!("failed to inspect report artifact {name}: {error}"))?
                .is_file()
            {
                return Err(format!("report artifact {name} is not a regular file"));
            }
            let mut bytes = Vec::new();
            file.take(MAX_REPORT_FILE_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| format!("failed to read report artifact {name}: {error}"))?;
            if bytes.len() as u64 > MAX_REPORT_FILE_BYTES {
                return Err(format!("report artifact {name} exceeds the 1 MiB limit"));
            }
            total_bytes += bytes.len() as u64;
            if total_bytes > max_total_bytes {
                return Err("report artifacts exceed their total size limit".to_string());
            }
            let value = if name.ends_with(".json") {
                serde_json::from_slice(&bytes)
                    .map_err(|error| format!("report artifact {name} is invalid JSON: {error}"))?
            } else {
                serde_json::Value::String(
                    String::from_utf8(bytes)
                        .map_err(|error| format!("report artifact {name} is not UTF-8: {error}"))?,
                )
            };
            artifacts.insert(name.to_string(), value);
        }
        Ok(serde_json::json!({
            "ok": true,
            "status": "retrieved",
            "schema_version": 1,
            "artifacts": artifacts
        }))
    }

    fn get_plan(&self, arguments: &serde_json::Value) -> serde_json::Value {
        let Some(plan_id) = arguments.get("plan_id").and_then(|value| value.as_str()) else {
            return error_value("invalid_arguments", "plan_id is required as a string");
        };
        if !valid_plan_id(plan_id) {
            return error_value(
                "invalid_arguments",
                "plan_id must be 64 lowercase hexadecimal characters",
            );
        }
        let plan = match read_cached_plan(plan_id) {
            Ok(plan) => plan,
            Err(error) => return error_value("plan_unavailable", &error),
        };
        // The plan cache is shared by every workspace of this user. When the
        // caller supplies a source path, bind the retrieval to that tree so a
        // plan ID cannot be used to read another workspace's plan.
        if let Some(requested_path) = arguments.get("path").and_then(|value| value.as_str()) {
            let path = match self.resolve_allowed_path(Some(requested_path)) {
                Ok(path) => path,
                Err(error) => return error_value("path_denied", &error),
            };
            match file_fingerprint(&path) {
                Ok(fingerprint)
                    if Some(fingerprint.as_str()) == plan["source_fingerprint"].as_str() => {}
                Ok(_) => {
                    return error_value(
                        "plan_source_mismatch",
                        "the cached plan does not belong to the requested source path",
                    )
                }
                Err(error) => return error_value("source_fingerprint_failed", &error.to_string()),
            }
        }
        serde_json::json!({
            "ok": true,
            "status": "retrieved",
            "schema_version": 1,
            "data": plan
        })
    }

    fn call_tool(&self, name: &str, arguments: &serde_json::Value) -> serde_json::Value {
        match name {
            "universal_start_conversion" => self.start_conversion_job(arguments),
            "universal_list_jobs" => self.list_jobs(),
            "universal_get_job_status" => self.get_job_status(arguments),
            "universal_get_job_result" => self.get_job_result(arguments),
            "universal_cancel_job" => self.cancel_job(arguments),
            "universal_preview_changes" => {
                let plan = self.call_tool("universal_create_plan", arguments);
                if plan.get("ok").and_then(|value| value.as_bool()) == Some(true) {
                    serde_json::json!({
                        "ok": true,
                        "status": "previewed",
                        "schema_version": 1,
                        "plan_id": plan["data"]["plan_id"],
                        "compatibility": plan["data"]["compatibility"],
                        "operations": plan["data"]["operations"],
                        "diagnostics": plan["data"]["diagnostics"],
                        "dependency_mappings": plan["data"]["dependency_mappings"],
                        "unsupported_features": plan["data"]["ir"]["unsupported_features"],
                        "ir_node_count": plan["data"]["ir"]["nodes"].as_array().map(Vec::len).unwrap_or_default()
                    })
                } else {
                    plan
                }
            }
            "universal_approve_plan" => {
                let action = arguments
                    .get("action")
                    .and_then(|value| value.as_str())
                    .unwrap_or("destructive-operation");
                let target = arguments
                    .get("exact_target")
                    .and_then(|value| value.as_str())
                    .unwrap_or("");
                if let Some(challenge_id) = arguments
                    .get("challenge_id")
                    .and_then(|value| value.as_str())
                {
                    if !valid_plan_id(challenge_id) {
                        return error_value("invalid_arguments", "challenge_id is invalid");
                    }
                    let root = match workspace_storage_root("approvals-v1", &self.allowed_root) {
                        Ok(root) => root,
                        Err(error) => return error_value("approval_storage_failed", &error),
                    };
                    let path = root.join(format!("{challenge_id}.json"));
                    let challenge = match read_approval_challenge(&root, &path) {
                        Ok(challenge) => challenge,
                        Err(error) => return error_value("approval_not_found", &error),
                    };
                    if let Err(error) = validate_approval_challenge(
                        &challenge,
                        challenge["action"].as_str().unwrap_or(""),
                        challenge["exact_target"].as_str().unwrap_or(""),
                    ) {
                        return error_value("approval_rejected", &error);
                    }
                    let approved =
                        approval_marker_is_valid(&root.join(format!("{challenge_id}.approved")));
                    let consumed = root.join(format!("{challenge_id}.consumed")).is_file();
                    return serde_json::json!({
                        "ok": true,
                        "status": if consumed { "consumed" } else if approved { "approved" } else { "pending" },
                        "schema_version": 1,
                        "approval_challenge": {
                            "challenge_id": challenge_id,
                            "action": challenge["action"],
                            "exact_target": challenge["exact_target"],
                            "expires_at_unix_ms": challenge["expires_at_unix_ms"]
                        }
                    });
                }
                if target.is_empty() {
                    return error_value("invalid_arguments", "exact_target is required");
                }
                match create_approval_challenge(&self.allowed_root, action, target) {
                    Ok(challenge) => serde_json::json!({
                        "ok": true,
                        "status": "approval-required",
                        "schema_version": 1,
                        "requires_approval": true,
                        "approval_challenge": challenge
                    }),
                    Err(error) => error_value("approval_challenge_failed", &error),
                }
            }
            "universal_retry_job" => self.retry_job(arguments),
            "universal_restore_backup" => {
                let Some(backup_id) = arguments.get("backup_id").and_then(|value| value.as_str())
                else {
                    return error_value("invalid_arguments", "backup_id is required");
                };
                let Some(destination) = arguments
                    .get("destination")
                    .and_then(|value| value.as_str())
                else {
                    return error_value("invalid_arguments", "destination is required");
                };
                let Some(challenge_id) = arguments
                    .get("challenge_id")
                    .and_then(|value| value.as_str())
                else {
                    return error_value("approval_required", "challenge_id is required");
                };
                let backup = match self.resolve_allowed_path(Some(backup_id)) {
                    Ok(path) => path,
                    Err(error) => return error_value("path_denied", &error),
                };
                let destination = match self.resolve_allowed_path(Some(destination)) {
                    Ok(path) => path,
                    Err(error) => return error_value("path_denied", &error),
                };
                let exact_target = restore_approval_target(&backup, &destination);
                if let Err(error) = consume_approval_challenge(
                    &self.allowed_root,
                    challenge_id,
                    "restore-backup",
                    &exact_target,
                ) {
                    return error_value("approval_rejected", &error);
                }
                match UniversalApplication.restore_backup(
                    &backup,
                    &destination,
                    "UNIVERSAL-RESTORE-CONFIRMED",
                ) {
                    Ok(_) => serde_json::json!({
                        "ok": true,
                        "status": "restored",
                        "schema_version": 1,
                        "backup": backup,
                        "destination": destination
                    }),
                    Err(error) => error_value("restore_failed", &error.to_string()),
                }
            }
            "universal_list_dependency_actions" => {
                let plan = self.call_tool("universal_create_plan", arguments);
                if plan.get("ok").and_then(|value| value.as_bool()) == Some(true) {
                    serde_json::json!({
                        "ok": true,
                        "status": "listed",
                        "schema_version": 1,
                        "dependency_actions": [],
                        "dependency_mappings": plan["data"]["dependency_mappings"],
                        "diagnostics": plan["data"]["diagnostics"],
                        "message": "No dependency installation action is implemented; mappings are informational only."
                    })
                } else {
                    plan
                }
            }
            "universal_install_toolchain" => error_value(
                "approval_required",
                "toolchain installation is unavailable: no trusted installer source is configured",
            ),
            "universal_get_capabilities" => {
                let pair_ids = partial_conversion_pair_ids();
                serde_json::json!({
                    "schema_version": 1,
                    "compiler": env!("CARGO_PKG_VERSION"),
                    "interfaces": ["cli", "mcp-stdio"],
                    "project_analysis": true,
                    "structured_spec_validation": true,
                    "locked_dependency_sbom": true,
                    "scaffold_targets": ["react-typescript", "python-fastapi"],
                    "semantic_source_conversion": true,
                    "semantic_source_conversion_status": "partial",
                    "mcp_features": ["bounded-jobs", "job-polling", "safe-boundary-cancellation", "tasks-extension", "progress-notifications", "elicitation"],
                    "mcp_elicitation_requires_protocol": "2026-07-28",
                    "partial_structural_conversion_pairs": pair_ids,
                    "mcp_write_operations": self.allow_new_output,
                    "mcp_authorization_source": self.authorization_source,
                    "mcp_authorized_output_roots": self.authorized_output_roots,
                    "mcp_authorization_error": self.authorization_error
                })
            }
            "universal_list_targets" => serde_json::json!({
                "schema_version": 1,
                "targets": [
                    {"id":"react-typescript-scaffold","kind":"scaffold","status":"implemented"},
                    {"id":"python-fastapi-scaffold","kind":"scaffold","status":"implemented"}
                ],
                "module_conversion_targets": module_conversion_targets(),
                "partial_structural_conversion_pairs": partial_conversion_pairs()
            }),
            "universal_list_plugins" => match dynamic_plugins_value() {
                Ok(dynamic) => serde_json::json!({
                    "ok": true,
                    "status": "listed",
                    "schema_version": 1,
                    "plugins": UniversalApplication.list_plugins(),
                    "dynamic_plugins": dynamic
                }),
                Err(error) => error_value("plugin_discovery_failed", &error),
            },
            "universal_get_plugin_info" => {
                let plugin_id = arguments.get("plugin_id").and_then(|value| value.as_str());
                match plugin_id {
                    Some(plugin_id) => {
                        if let Some(plugin) = UniversalApplication
                            .list_plugins()
                            .into_iter()
                            .find(|plugin| plugin.id == plugin_id)
                        {
                            return serde_json::json!({
                                "ok": true,
                                "status": "retrieved",
                                "schema_version": 1,
                                "plugin": plugin
                            });
                        }
                        match dynamic_plugins_value() {
                            Ok(dynamic) => match dynamic
                                .into_iter()
                                .find(|plugin| plugin["id"].as_str() == Some(plugin_id))
                            {
                                Some(plugin) => serde_json::json!({
                                    "ok": true,
                                    "status": "retrieved",
                                    "schema_version": 1,
                                    "plugin": plugin
                                }),
                                None => error_value("plugin_not_found", "plugin is not registered"),
                            },
                            Err(error) => error_value("plugin_discovery_failed", &error),
                        }
                    }
                    None => error_value("invalid_arguments", "plugin_id is required as a string"),
                }
            }
            "universal_check_compatibility" => {
                let source = arguments.get("source").and_then(|value| value.as_str());
                let target = arguments.get("target").and_then(|value| value.as_str());
                match (source, target) {
                    (Some(source), Some(target)) => {
                        let (status, diagnostic) = compatibility_report(source, target);
                        serde_json::json!({
                            "schema_version": 1,
                            "status": status,
                            "source": source,
                            "target": target,
                            "diagnostic": diagnostic
                        })
                    }
                    _ => error_value(
                        "invalid_arguments",
                        "source and target are required strings",
                    ),
                }
            }
            "universal_validate_spec" => {
                let text = arguments.get("toml").and_then(|value| value.as_str());
                match text {
                    Some(text) => match validate_and_parse(text) {
                        Ok(spec) => serde_json::json!({
                            "ok": true, "status": "valid", "schema_version": 1, "data": spec
                        }),
                        Err(error) => error_value("invalid_spec", &error.to_string()),
                    },
                    None => error_value("invalid_arguments", "toml is required as a string"),
                }
            }
            "universal_validate_output" => {
                let requested_path = arguments.get("path").and_then(|value| value.as_str());
                let path = match self.resolve_allowed_path(requested_path) {
                    Ok(path) => path,
                    Err(error) => return error_value("path_denied", &error),
                };
                if !path.is_dir() {
                    return error_value("output_not_found", "output path does not exist");
                }
                let targets = output_validation_targets(&path);
                let frontend_present = path.join("frontend").join("package.json").is_file();
                let rust_backend_present =
                    !targets.rust_models.is_empty() || !targets.rust_crates.is_empty();
                let go_backend_present = !targets.go_modules.is_empty();
                serde_json::json!({
                    "ok": true,
                    "status": "inspected",
                    "schema_version": 1,
                    "build_status": "not-run",
                    "test_status": "not-run",
                    "frontend_present": frontend_present,
                    "python_backend_present": targets.python_backend_present,
                    "rust_backend_present": rust_backend_present,
                    "go_backend_present": go_backend_present,
                    "backend_present": targets.python_backend_present || rust_backend_present || go_backend_present,
                    "toolchains": {
                        "rust": if rust_backend_present {
                            version_of("rustc", "--version")
                        } else {
                            Some("not-required".to_string())
                        },
                        "node": if frontend_present {
                            version_of("node", "--version")
                        } else {
                            Some("not-required".to_string())
                        },
                        "npm": if frontend_present {
                            version_of("npm", "--version")
                        } else {
                            Some("not-required".to_string())
                        },
                        "python": if targets.python_backend_present {
                            version_of("python", "--version")
                        } else {
                            Some("not-required".to_string())
                        },
                        "go": if go_backend_present {
                            version_of("go", "version")
                        } else {
                            Some("not-required".to_string())
                        }
                    },
                    "message": "No build or test command was selected or approved."
                })
            }
            "universal_get_conversion_report" => {
                let requested_path = arguments.get("path").and_then(|value| value.as_str());
                match self.read_report(requested_path) {
                    Ok(report) => report,
                    Err(error) => error_value("report_unavailable", &error),
                }
            }
            "universal_get_sbom" => match generate_sbom() {
                Ok(sbom) => sbom,
                Err(error) => error_value("sbom_failed", &error),
            },
            "universal_get_diagnostics" => {
                let requested_path = arguments.get("path").and_then(|value| value.as_str());
                match self.read_report(requested_path) {
                    Ok(report) => serde_json::json!({
                        "ok": true,
                        "status": "retrieved",
                        "schema_version": 1,
                        "diagnostics": report["artifacts"]["diagnostics.json"]
                    }),
                    Err(error) => error_value("diagnostics_unavailable", &error),
                }
            }
            "universal_get_validation_results" => {
                let requested_path = arguments.get("path").and_then(|value| value.as_str());
                match self.read_report(requested_path) {
                    Ok(report) => {
                        let manifest = &report["artifacts"]["universal.manifest.json"];
                        serde_json::json!({
                            "ok": true,
                            "status": "retrieved",
                            "schema_version": 1,
                            "operation": manifest["operation"],
                            "target": manifest["target"],
                            "conversion_status": manifest["status"],
                            "build_status": manifest["build_status"],
                            "test_status": manifest["test_status"],
                            "validation": manifest["validation"],
                            "diagnostics": report["artifacts"]["diagnostics.json"]
                        })
                    }
                    Err(error) => error_value("validation_results_unavailable", &error),
                }
            }
            "universal_get_provenance" => {
                let requested_path = arguments.get("path").and_then(|value| value.as_str());
                match self.read_report(requested_path) {
                    Ok(report) => serde_json::json!({
                        "ok": true,
                        "status": "retrieved",
                        "schema_version": 1,
                        "provenance": report["artifacts"]["provenance.json"]
                    }),
                    Err(error) => error_value("provenance_unavailable", &error),
                }
            }
            "universal_toolchains" => toolchains_value(),
            "universal_compare_projects" => {
                let first = arguments.get("path_a").and_then(|value| value.as_str());
                let second = arguments.get("path_b").and_then(|value| value.as_str());
                match (first, second) {
                    (Some(first), Some(second)) => {
                        let first = match self.resolve_allowed_path(Some(first)) {
                            Ok(path) => path,
                            Err(error) => return error_value("path_denied", &error),
                        };
                        let second = match self.resolve_allowed_path(Some(second)) {
                            Ok(path) => path,
                            Err(error) => return error_value("path_denied", &error),
                        };
                        match (
                            UniversalApplication.analyze(&first),
                            UniversalApplication.analyze(&second),
                        ) {
                            (Ok(a), Ok(b)) => match compare_project_files(&first, &second) {
                                Ok(file_changes) => serde_json::json!({
                                    "ok": true,
                                    "status": "compared",
                                    "schema_version": 1,
                                    "path_a": a.data.root,
                                    "path_b": b.data.root,
                                    "languages_a": a.data.languages,
                                    "languages_b": b.data.languages,
                                    "frameworks_a": a.data.frameworks,
                                    "frameworks_b": b.data.frameworks,
                                    "dependencies_a": a.data.dependencies,
                                    "dependencies_b": b.data.dependencies,
                                    "file_changes": project_file_changes_json(file_changes)
                                }),
                                Err(error) => error_value("comparison_failed", &error.to_string()),
                            },
                            (Err(error), _) | (_, Err(error)) => {
                                error_value("analysis_failed", &error.to_string())
                            }
                        }
                    }
                    _ => error_value(
                        "invalid_arguments",
                        "path_a and path_b are required strings",
                    ),
                }
            }
            "universal_parse_typescript" => {
                let requested_path = arguments.get("path").and_then(|value| value.as_str());
                let path = match self.resolve_allowed_path(requested_path) {
                    Ok(path) => path,
                    Err(error) => return error_value("path_denied", &error),
                };
                match UniversalApplication.parse_typescript_syntax(&path) {
                    Ok(report) => match serde_json::to_value(report) {
                        Ok(value) => value,
                        Err(error) => error_value("serialization_error", &error.to_string()),
                    },
                    Err(error) => error_value("parse_failed", &error.to_string()),
                }
            }
            "universal_list_backups" => {
                let requested_path = arguments.get("path").and_then(|value| value.as_str());
                let path = match self.resolve_allowed_path(requested_path) {
                    Ok(path) => path,
                    Err(error) => return error_value("path_denied", &error),
                };
                match UniversalApplication.list_backups(&path) {
                    Ok(backups) => serde_json::json!({
                        "ok": true,
                        "status": "listed",
                        "schema_version": 1,
                        "backups": backups
                    }),
                    Err(error) => error_value("backup_list_failed", &error.to_string()),
                }
            }
            "universal_history" => {
                let requested_path = arguments.get("path").and_then(|value| value.as_str());
                let path = match self.resolve_allowed_path(requested_path) {
                    Ok(path) => path,
                    Err(error) => return error_value("path_denied", &error),
                };
                match UniversalApplication.list_history(&path) {
                    Ok(history) => serde_json::json!({
                        "ok": true,
                        "status": "listed",
                        "schema_version": 1,
                        "history": history
                    }),
                    Err(error) => error_value("history_list_failed", &error.to_string()),
                }
            }
            "universal_inspect_transactions" => {
                let requested_path = arguments.get("path").and_then(|value| value.as_str());
                let path = match self.resolve_allowed_path(requested_path) {
                    Ok(path) => path,
                    Err(error) => return error_value("path_denied", &error),
                };
                match UniversalApplication.recover_transactions(&path, false, None) {
                    Ok(report) => match serde_json::to_value(report) {
                        Ok(value) => value,
                        Err(error) => error_value("serialization_error", &error.to_string()),
                    },
                    Err(error) => error_value("transaction_inspection_failed", &error.to_string()),
                }
            }
            "universal_create_plan" | "universal_create_conversion_plan" => {
                let text = arguments.get("toml").and_then(|value| value.as_str());
                let requested_path = arguments.get("path").and_then(|value| value.as_str());
                let path = match self.resolve_allowed_path(requested_path) {
                    Ok(path) => path,
                    Err(error) => return error_value("path_denied", &error),
                };
                match text {
                    Some(text) => match validate_and_parse(text) {
                        Ok(spec) => match UniversalApplication.create_plan(&path, &spec) {
                            Ok(plan) => match serde_json::to_value(plan) {
                                Ok(value) => value,
                                Err(error) => {
                                    error_value("serialization_error", &error.to_string())
                                }
                            },
                            Err(error) => error_value("plan_failed", &error.to_string()),
                        },
                        Err(error) => error_value("invalid_spec", &error.to_string()),
                    },
                    None => error_value("invalid_arguments", "toml is required as a string"),
                }
            }
            "universal_get_plan" => self.get_plan(arguments),
            "universal_get_ir_summary" => {
                let plan = self.call_tool("universal_create_plan", arguments);
                if plan.get("ok").and_then(|value| value.as_bool()) != Some(true) {
                    return plan;
                }
                serde_json::json!({
                    "ok": true,
                    "status": "summarized",
                    "schema_version": 1,
                    "plan_id": plan["data"]["plan_id"],
                    "compatibility": plan["data"]["compatibility"],
                    "ir": plan["data"]["ir"]
                })
            }
            "universal_analyze_project"
            | "universal_list_projects"
            | "universal_detect_languages" => {
                let requested_path = arguments.get("path").and_then(|value| value.as_str());
                let path = match self.resolve_allowed_path(requested_path) {
                    Ok(path) => path,
                    Err(error) => return error_value("path_denied", &error),
                };
                match UniversalApplication.analyze(&path) {
                    Ok(analysis) => match name {
                        "universal_analyze_project" => serde_json::to_value(analysis)
                            .unwrap_or_else(|error| {
                                error_value("serialization_error", &error.to_string())
                            }),
                        "universal_list_projects" => serde_json::json!({
                            "ok": true,
                            "status": "listed",
                            "root": analysis.data.root,
                            "projects": analysis.data.candidate_projects,
                            "workspace_members": analysis.data.workspace_members,
                            "local_dependency_edges": analysis.data.local_dependency_edges
                        }),
                        _ => serde_json::json!({
                            "ok": true,
                            "status": "detected",
                            "languages": analysis.data.languages,
                            "frameworks": analysis.data.frameworks
                        }),
                    },
                    Err(error) => error_value("analysis_failed", &error.to_string()),
                }
            }
            "universal_get_project_inventory" => {
                let requested_path = arguments.get("path").and_then(|value| value.as_str());
                let path = match self.resolve_allowed_path(requested_path) {
                    Ok(path) => path,
                    Err(error) => return error_value("path_denied", &error),
                };
                match universal_project::read_project_inventory(&path) {
                    Ok(inventory) => serde_json::json!({
                        "ok": true,
                        "status": "inventoried",
                        "data": inventory.to_json()
                    }),
                    Err(error) => error_value("inventory_failed", &error.to_string()),
                }
            }
            "universal_get_compatibility_matrix" => {
                let requested_path = arguments.get("path").and_then(|value| value.as_str());
                let path = match self.resolve_allowed_path(requested_path) {
                    Ok(path) => path,
                    Err(error) => return error_value("path_denied", &error),
                };
                let inventory = match universal_project::read_project_inventory(&path) {
                    Ok(inventory) => inventory,
                    Err(error) => return error_value("inventory_failed", &error.to_string()),
                };
                let mut request = universal_project::SelectionRequest::default();
                match arguments.get("sources") {
                    Some(serde_json::Value::String(text)) => {
                        let trimmed = text.trim();
                        if !matches!(trimmed, "" | "all" | "all-supported") {
                            request.languages = split_csv(Some(trimmed));
                        }
                    }
                    Some(serde_json::Value::Array(items)) => {
                        request.languages = items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect();
                    }
                    _ => {}
                }
                let selection = match request.resolve(&inventory) {
                    Ok(selection) => selection,
                    Err(error) => return error_value("invalid_arguments", &error.to_string()),
                };
                let target_names: Vec<String> = match arguments.get("targets") {
                    Some(serde_json::Value::Array(items)) => items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect(),
                    Some(serde_json::Value::String(text)) => split_csv(Some(text)),
                    _ => Vec::new(),
                };
                if target_names.is_empty() {
                    return error_value(
                        "invalid_arguments",
                        "`targets` (for example [\"rust\", \"go\"]) is required",
                    );
                }
                let mut outputs = Vec::new();
                for name in &target_names {
                    match output_spec_for_target_name(name) {
                        Ok(spec) => outputs.push(spec),
                        Err(error) => return error_value("invalid_arguments", &error),
                    }
                }
                let matrix = universal_application::compatibility_matrix(
                    &inventory,
                    &selection,
                    &outputs,
                    universal_config::UnsupportedSourcePolicy::Fail,
                );
                let decision = universal_application::preflight_decision(
                    &matrix,
                    universal_config::UnsupportedSourcePolicy::Fail,
                );
                let allows = matrix["allows_full_conversion"].as_bool().unwrap_or(false);
                serde_json::json!({
                    "ok": allows,
                    "status": if allows { "compatible" } else { "blocked" },
                    "data": matrix,
                    "preflight": match &decision {
                        Ok(value) => value.clone(),
                        Err(message) => serde_json::json!({"status": "refused", "error": message}),
                    }
                })
            }
            _ => error_value("unknown_tool", &format!("unknown tool `{name}`")),
        }
    }
}

fn error_value(code: &str, message: &str) -> serde_json::Value {
    serde_json::json!({"ok":false,"status":"failed","code":code,"error":message})
}

fn restore_approval_target(backup: &Path, destination: &Path) -> String {
    format!(
        "backup={}\ndestination={}",
        backup.to_string_lossy(),
        destination.to_string_lossy()
    )
}

fn workspace_storage_root(namespace: &str, workspace: &Path) -> Result<PathBuf, String> {
    let workspace = workspace
        .canonicalize()
        .map_err(|error| format!("workspace is unavailable: {error}"))?;
    let mut identity = workspace.to_string_lossy().into_owned();
    if cfg!(windows) {
        identity = identity.to_lowercase();
    }
    let workspace_id = sha256_hex(identity.as_bytes());
    create_private_state_directory(&user_state_root(namespace)?.join(workspace_id))
}

fn user_state_root(namespace: &str) -> Result<PathBuf, String> {
    let state_base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .map(PathBuf::from)
                    .map(|home| home.join("AppData").join("Local"))
            })
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join("Library").join("Application Support"))
    } else {
        std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .map(|home| home.join(".local").join("state"))
            })
    }
    .ok_or_else(|| "could not determine the current user's state directory".to_string())?;
    if !state_base.is_absolute() {
        return Err("the current user's state directory must be an absolute path".to_string());
    }
    create_private_state_directory(&state_base.join("universal").join(namespace))
}

fn create_private_state_directory(root: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(root)
        .map_err(|error| format!("could not create workspace state directory: {error}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("could not restrict workspace state permissions: {error}"))?;
    }
    root.canonicalize()
        .map_err(|error| format!("could not resolve workspace state directory: {error}"))
}

fn plugin_store() -> Result<universal_plugin_runtime::PluginStore, String> {
    universal_plugin_runtime::PluginStore::open(user_state_root("plugins-v1")?)
        .map_err(|error| error.to_string())
}

/// Adapter that lets an installed process-isolated plugin act as a conversion
/// backend. The plugin runs as a subprocess; no plugin code enters this process.
struct PluginBackend {
    plugin_id: String,
    version: String,
    bundle_digest: String,
    process: std::cell::RefCell<universal_plugin_runtime::PluginRunner>,
}

/// Directory under the staged output root that one plugin backend's files
/// must stay under. The pipeline writes external-backend files beneath a
/// `backend/` segment, so the adapter confines this dispatch there and
/// re-roots the validated result back to the pipeline's expected shape.
const PLUGIN_BACKEND_OUTPUT_DIRECTORY: &str = "backend";

impl universal_application::ExternalBackend for PluginBackend {
    fn id(&self) -> &str {
        &self.plugin_id
    }

    fn version(&self) -> Option<&str> {
        Some(&self.version)
    }

    fn bundle_digest(&self) -> Option<&str> {
        Some(&self.bundle_digest)
    }

    fn generate(
        &self,
        ir: &universal_core::SemanticIr,
    ) -> Result<Vec<universal_plugin_api::GeneratedFile>, String> {
        let mut process = self.process.borrow_mut();
        let ir_value = serde_json::to_value(ir).map_err(|error| error.to_string())?;
        let params = universal_plugin_runtime::backend_generate_params(
            &ir_value,
            &self.plugin_id,
            None,
            Some(PLUGIN_BACKEND_OUTPUT_DIRECTORY),
        )
        .map_err(|error| error.to_string())?;
        let response = process
            .request("backend.generate", Some(&params))
            .map_err(|error| error.to_string())?;
        // Confined validation: every returned path must lie under the claimed
        // output directory. Legacy plugins that return unprefixed paths are
        // rejected here, then the validated files are re-rooted back under
        // `backend/` for the pipeline's staging writer.
        let confined = universal_plugin_runtime::validate_backend_result_confined(
            PLUGIN_BACKEND_OUTPUT_DIRECTORY,
            &response,
        )
        .map_err(|error| error.to_string())?;
        Ok(confined
            .into_iter()
            .map(|file| universal_plugin_api::GeneratedFile {
                relative_path: format!("{PLUGIN_BACKEND_OUTPUT_DIRECTORY}/{}", file.relative_path),
                contents: file.contents,
            })
            .collect())
    }
}

fn external_module_plugin_id(spec: &universal_core::ArchitectureSpec) -> Option<String> {
    let mut external = universal_application::module_targets(spec)?
        .into_iter()
        .filter_map(|(_, target)| match target {
            universal_application::ModuleTarget::External(id) => Some(id),
            _ => None,
        });
    let first = external.next();
    if external.next().is_some() {
        return None;
    }
    first
}

fn dynamic_backend(plugin_id: &str) -> Result<PluginBackend, String> {
    let store = plugin_store()?;
    let plugins = store.discover().map_err(|error| error.to_string())?;
    let plugin = plugins
        .into_iter()
        .find(|plugin| plugin.manifest.id == plugin_id)
        .ok_or_else(|| format!("plugin `{plugin_id}` is not installed"))?;
    if plugin.manifest.kind != "target_backend" {
        return Err(format!("plugin `{plugin_id}` is not a target backend"));
    }
    let process = universal_plugin_runtime::PluginRunner::open(
        &plugin,
        universal_plugin_runtime::DEFAULT_PLUGIN_REQUEST_TIMEOUT,
    )
    .map_err(|error| error.to_string())?;
    Ok(PluginBackend {
        plugin_id: plugin_id.to_string(),
        version: plugin.manifest.version.clone(),
        bundle_digest: plugin.fingerprint().map_err(|error| error.to_string())?,
        process: std::cell::RefCell::new(process),
    })
}

/// Adapter that lets an installed process-isolated plugin act as a language
/// frontend. Its IR is validated by the host before any backend sees it.
struct PluginFrontend {
    plugin_id: String,
    version: String,
    bundle_digest: String,
    process: std::cell::RefCell<universal_plugin_runtime::PluginRunner>,
}

impl universal_application::ExternalFrontend for PluginFrontend {
    fn id(&self) -> &str {
        &self.plugin_id
    }

    fn version(&self) -> Option<&str> {
        Some(&self.version)
    }

    fn bundle_digest(&self) -> Option<&str> {
        Some(&self.bundle_digest)
    }

    fn parse(&self, sources: &[(String, Vec<u8>)]) -> Result<universal_core::SemanticIr, String> {
        let mut process = self.process.borrow_mut();
        let files = sources
            .iter()
            .map(|(path, contents)| universal_plugin_api::SourceFile {
                path: path.clone(),
                contents: String::from_utf8_lossy(contents).into_owned(),
            })
            .collect::<Vec<_>>();
        let sent_paths = files
            .iter()
            .map(|file| file.path.clone())
            .collect::<Vec<_>>();
        // Empty scope: params are byte-identical to the legacy {"files": [...]}
        // shape, so existing plugins keep working unchanged.
        let params = universal_plugin_runtime::frontend_parse_params(
            &files,
            &universal_plugin_api::FrontendScope::default(),
        )
        .map_err(|error| error.to_string())?;
        let response = process
            .request("frontend.parse", Some(&params))
            .map_err(|error| error.to_string())?;
        // If the plugin claims consumed files, every claim must name a sent
        // file exactly, and every sent file must be claimed.
        if let Some(claim) = universal_plugin_runtime::validate_frontend_result_consumed_files(
            &sent_paths,
            &response,
        )
        .map_err(|error| error.to_string())?
        {
            claim.ensure_complete().map_err(|error| error.to_string())?;
        }
        universal_core::SemanticIr::from_json_value(&response["ir"])
            .map_err(|error| format!("plugin returned invalid semantic IR: {error}"))
    }
}

/// Adapter that selects one built-in semantic frontend for a module
/// conversion, so a project containing several source languages can be
/// converted one language at a time. Its IR is validated by the host exactly
/// like an external frontend's IR.
struct SourceLanguageFrontend {
    language: SourceLanguageSelection,
}

impl SourceLanguageFrontend {
    fn new(language: SourceLanguageSelection) -> Self {
        Self { language }
    }
}

impl universal_application::ExternalFrontend for SourceLanguageFrontend {
    fn id(&self) -> &str {
        match self.language {
            SourceLanguageSelection::TypeScript => "builtin-typescript",
            SourceLanguageSelection::JavaScript => "builtin-javascript",
            SourceLanguageSelection::Python => "builtin-python",
            SourceLanguageSelection::Go => "builtin-go",
            SourceLanguageSelection::Java => "builtin-java",
            SourceLanguageSelection::Rust => "builtin-rust",
            SourceLanguageSelection::C => "builtin-c",
            SourceLanguageSelection::Cpp => "builtin-cpp",
            SourceLanguageSelection::CSharp => "builtin-csharp",
            SourceLanguageSelection::Kotlin => "builtin-kotlin",
            SourceLanguageSelection::Dart => "builtin-dart",
            SourceLanguageSelection::Swift => "builtin-swift",
            SourceLanguageSelection::Scala => "builtin-scala",
            SourceLanguageSelection::Zig => "builtin-zig",
            SourceLanguageSelection::Php => "builtin-php",
            SourceLanguageSelection::VBNet => "builtin-vbnet",
            SourceLanguageSelection::ObjectiveC => "builtin-objective-c",
        }
    }

    fn version(&self) -> Option<&str> {
        Some(env!("CARGO_PKG_VERSION"))
    }

    fn parse(&self, sources: &[(String, Vec<u8>)]) -> Result<universal_core::SemanticIr, String> {
        let selected = sources
            .iter()
            .filter(|(path, _)| self.language.matches_path(path))
            .cloned()
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err(format!(
                "no {} source files were found in the project",
                self.language.id()
            ));
        }
        let extracted = match self.language {
            SourceLanguageSelection::TypeScript | SourceLanguageSelection::JavaScript => {
                universal_project::extract_typescript_semantic_ir(&selected)
            }
            SourceLanguageSelection::Python => {
                universal_project::extract_python_semantic_ir(&selected)
            }
            SourceLanguageSelection::Go => universal_project::extract_go_semantic_ir(&selected),
            SourceLanguageSelection::Java => universal_project::extract_java_semantic_ir(&selected),
            SourceLanguageSelection::Rust => universal_project::extract_rust_semantic_ir(&selected),
            SourceLanguageSelection::C => universal_project::extract_c_semantic_ir(&selected),
            SourceLanguageSelection::Cpp => universal_project::extract_cpp_semantic_ir(&selected),
            SourceLanguageSelection::CSharp => {
                universal_project::extract_csharp_semantic_ir(&selected)
            }
            SourceLanguageSelection::Kotlin => {
                universal_project::extract_kotlin_semantic_ir(&selected)
            }
            SourceLanguageSelection::Dart => universal_project::extract_dart_semantic_ir(&selected),
            SourceLanguageSelection::Swift => {
                universal_project::extract_swift_semantic_ir(&selected)
            }
            SourceLanguageSelection::Scala => {
                universal_project::extract_scala_semantic_ir(&selected)
            }
            SourceLanguageSelection::Zig => universal_project::extract_zig_semantic_ir(&selected),
            SourceLanguageSelection::Php => universal_project::extract_php_semantic_ir(&selected),
            SourceLanguageSelection::VBNet => {
                universal_project::extract_vbnet_semantic_ir(&selected)
            }
            SourceLanguageSelection::ObjectiveC => {
                universal_project::extract_objc_semantic_ir(&selected)
            }
        };
        extracted.map_err(|error| error.to_string())
    }
}

fn dynamic_frontend(plugin_id: &str) -> Result<PluginFrontend, String> {
    let store = plugin_store()?;
    let plugins = store.discover().map_err(|error| error.to_string())?;
    let plugin = plugins
        .into_iter()
        .find(|plugin| plugin.manifest.id == plugin_id)
        .ok_or_else(|| format!("plugin `{plugin_id}` is not installed"))?;
    if plugin.manifest.kind != "language_frontend" {
        return Err(format!("plugin `{plugin_id}` is not a language frontend"));
    }
    let process = universal_plugin_runtime::PluginRunner::open(
        &plugin,
        universal_plugin_runtime::DEFAULT_PLUGIN_REQUEST_TIMEOUT,
    )
    .map_err(|error| error.to_string())?;
    Ok(PluginFrontend {
        plugin_id: plugin_id.to_string(),
        version: plugin.manifest.version.clone(),
        bundle_digest: plugin.fingerprint().map_err(|error| error.to_string())?,
        process: std::cell::RefCell::new(process),
    })
}

/// Adapter that lets an installed process-isolated plugin propose dependency
/// mappings. Every proposal is validated by the host before use.
struct PluginDependencyResolver {
    plugin_id: String,
    version: String,
    bundle_digest: String,
    process: std::cell::RefCell<universal_plugin_runtime::PluginRunner>,
}

impl universal_application::ExternalDependencyResolver for PluginDependencyResolver {
    fn id(&self) -> &str {
        &self.plugin_id
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn resolve(
        &self,
        request: &universal_application::DependencyResolutionRequest,
    ) -> Result<serde_json::Value, String> {
        let params = serde_json::to_value(request)
            .map_err(|error| format!("dependency request could not be serialized: {error}"))?;
        self.process
            .borrow_mut()
            .request("dependency.resolve", Some(&params))
            .map_err(|error| error.to_string())
    }
}

fn dynamic_dependency_resolver(plugin_id: &str) -> Result<PluginDependencyResolver, String> {
    let store = plugin_store()?;
    let plugins = store.discover().map_err(|error| error.to_string())?;
    let plugin = plugins
        .into_iter()
        .find(|plugin| plugin.manifest.id == plugin_id)
        .ok_or_else(|| format!("plugin `{plugin_id}` is not installed"))?;
    if plugin.manifest.kind != "dependency_mapper" {
        return Err(format!("plugin `{plugin_id}` is not a dependency mapper"));
    }
    let process = universal_plugin_runtime::PluginRunner::open(
        &plugin,
        universal_plugin_runtime::DEFAULT_PLUGIN_REQUEST_TIMEOUT,
    )
    .map_err(|error| error.to_string())?;
    Ok(PluginDependencyResolver {
        plugin_id: plugin_id.to_string(),
        version: plugin.manifest.version.clone(),
        bundle_digest: plugin.fingerprint().map_err(|error| error.to_string())?,
        process: std::cell::RefCell::new(process),
    })
}

/// Adapter that lets an installed process-isolated plugin validate staged
/// output. The host, not the plugin, decides whether publication proceeds.
struct PluginValidator {
    plugin_id: String,
    version: String,
    bundle_digest: String,
    process: std::cell::RefCell<universal_plugin_runtime::PluginRunner>,
}

impl universal_application::ExternalValidator for PluginValidator {
    fn id(&self) -> &str {
        &self.plugin_id
    }

    fn version(&self) -> &str {
        &self.version
    }

    fn validate(
        &self,
        request: &universal_application::ValidatorRequest,
    ) -> Result<serde_json::Value, String> {
        let params = serde_json::to_value(request)
            .map_err(|error| format!("validator request could not be serialized: {error}"))?;
        self.process
            .borrow_mut()
            .request("validator.validate", Some(&params))
            .map_err(|error| error.to_string())
    }
}

fn dynamic_validator(plugin_id: &str) -> Result<PluginValidator, String> {
    let store = plugin_store()?;
    let plugins = store.discover().map_err(|error| error.to_string())?;
    let plugin = plugins
        .into_iter()
        .find(|plugin| plugin.manifest.id == plugin_id)
        .ok_or_else(|| format!("plugin `{plugin_id}` is not installed"))?;
    if plugin.manifest.kind != "validator" {
        return Err(format!("plugin `{plugin_id}` is not a validator"));
    }
    let process = universal_plugin_runtime::PluginRunner::open(
        &plugin,
        universal_plugin_runtime::DEFAULT_PLUGIN_REQUEST_TIMEOUT,
    )
    .map_err(|error| error.to_string())?;
    Ok(PluginValidator {
        plugin_id: plugin_id.to_string(),
        version: plugin.manifest.version.clone(),
        bundle_digest: plugin.fingerprint().map_err(|error| error.to_string())?,
        process: std::cell::RefCell::new(process),
    })
}

fn dynamic_plugins_value() -> Result<Vec<serde_json::Value>, String> {
    let plugins = plugin_store()?
        .discover()
        .map_err(|error| error.to_string())?;
    plugins
        .into_iter()
        .map(|plugin| {
            Ok(serde_json::json!({
                "id": plugin.manifest.id,
                "kind": plugin.manifest.kind,
                "version": plugin.manifest.version,
                "source": plugin.manifest.source,
                "target": plugin.manifest.target,
                "license": plugin.manifest.license,
                "bundle_sha256": plugin.fingerprint().map_err(|error| error.to_string())?,
                "status": "installed-dynamic",
                "conformance_status": "run `universal plugins conformance <id>`",
                "directory": plugin.directory
            }))
        })
        .collect()
}

fn valid_persisted_job_id(job_id: &str) -> bool {
    !job_id.is_empty()
        && job_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn current_workspace() -> Result<PathBuf, (i32, String)> {
    std::env::current_dir().map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))
}

/// Reads one persisted MCP job record for the current canonical workspace.
fn read_workspace_job(workspace: &Path, job_id: &str) -> Result<serde_json::Value, (i32, String)> {
    if !valid_persisted_job_id(job_id) {
        return Err((EXIT_INVALID_ARGUMENT, "invalid job ID".to_string()));
    }
    let path = workspace_storage_root("jobs-v1", workspace)
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?
        .join(format!("{job_id}.json"));
    let bytes = std::fs::read(&path)
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, format!("job unavailable: {error}")))?;
    serde_json::from_slice(&bytes).map_err(|error| {
        (
            EXIT_FAILED_PREFLIGHT,
            format!("job record malformed: {error}"),
        )
    })
}

/// Renders the persisted final result or terminal error of one job.
fn job_result_value(
    job_id: &str,
    job: &serde_json::Value,
) -> Result<serde_json::Value, (i32, String)> {
    match job["status"].as_str().unwrap_or("unknown") {
        "succeeded" => Ok(serde_json::json!({
            "ok": true,
            "status": "succeeded",
            "schema_version": 1,
            "job_id": job_id,
            "result": job["result"]
        })),
        status @ ("failed" | "cancelled" | "recovered") => Ok(serde_json::json!({
            "ok": false,
            "status": status,
            "schema_version": 1,
            "job_id": job_id,
            "error": job["error"]
        })),
        _ => Err((EXIT_UNSUPPORTED, "job has no final result yet".to_string())),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn create_approval_challenge(
    workspace: &Path,
    action: &str,
    exact_target: &str,
) -> Result<serde_json::Value, String> {
    const APPROVAL_LIFETIME_MS: u64 = 5 * 60 * 1000;
    if action != "restore-backup" {
        return Err(format!("approval action `{action}` is not implemented"));
    }
    if exact_target.is_empty() || exact_target.len() > 4096 {
        return Err("exact_target must contain between 1 and 4096 bytes".to_string());
    }
    let root = workspace_storage_root("approvals-v1", workspace)?;
    let entries = std::fs::read_dir(&root)
        .map_err(|error| format!("could not inspect approval storage: {error}"))?
        .count();
    if entries >= 512 {
        return Err("approval challenge capacity is exhausted".to_string());
    }
    let created_at_unix_ms = unix_time_ms()?;
    let nonce = format!(
        "{}\0{}\0{}\0{}\0{}\0{}",
        created_at_unix_ms,
        std::process::id(),
        root.display(),
        action,
        exact_target,
        APPROVAL_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let challenge_id = sha256_hex(nonce.as_bytes());
    let phrase = format!("UNIVERSAL-APPROVE-{challenge_id}");
    let challenge = serde_json::json!({
        "schema_version": 1,
        "challenge_id": challenge_id,
        "action": action,
        "exact_target": exact_target,
        "required_phrase": phrase,
        "created_at_unix_ms": created_at_unix_ms,
        "expires_at_unix_ms": created_at_unix_ms.saturating_add(APPROVAL_LIFETIME_MS)
    });
    let path = root.join(format!("{challenge_id}.json"));
    write_new_private_file(
        &path,
        &serde_json::to_vec_pretty(&challenge).map_err(|error| error.to_string())?,
    )?;
    Ok(serde_json::json!({
        "schema_version": 1,
        "challenge_id": challenge_id,
        "action": action,
        "exact_target": exact_target,
        "created_at_unix_ms": created_at_unix_ms,
        "expires_at_unix_ms": challenge["expires_at_unix_ms"],
        "status": "pending",
        "approval_instructions": "A user must run `universal approve <challenge-id>` in this workspace and confirm the displayed action and target in the local terminal."
    }))
}

fn consume_approval_challenge(
    workspace: &Path,
    challenge_id: &str,
    action: &str,
    exact_target: &str,
) -> Result<serde_json::Value, String> {
    if !valid_plan_id(challenge_id) {
        return Err("challenge_id must be 64 lowercase hexadecimal characters".to_string());
    }
    let root = workspace_storage_root("approvals-v1", workspace)?;
    let path = root.join(format!("{challenge_id}.json"));
    let challenge = read_approval_challenge(&root, &path)?;
    validate_approval_challenge(&challenge, action, exact_target)?;
    let approved_path = root.join(format!("{challenge_id}.approved"));
    if !approval_marker_is_valid(&approved_path) {
        return Err("approval has not been granted through the local CLI".to_string());
    }
    let consumed_path = root.join(format!("{challenge_id}.consumed"));
    write_new_private_file(&consumed_path, b"consumed\n")
        .map_err(|error| format!("approval challenge has already been consumed: {error}"))?;
    Ok(challenge)
}

fn approve_challenge_from_cli(
    challenge_id: &str,
    confirmation: Option<&str>,
    json_output: bool,
) -> Result<(), (i32, String)> {
    if !valid_plan_id(challenge_id) {
        return Err((
            EXIT_INVALID_ARGUMENT,
            "challenge_id must be 64 lowercase hexadecimal characters".to_string(),
        ));
    }
    if confirmation.is_some() {
        return Err((
            EXIT_INVALID_ARGUMENT,
            "approval cannot use --confirm; it requires an interactive local terminal".to_string(),
        ));
    }
    if !io::stdin().is_terminal() {
        return Err((
            EXIT_INVALID_ARGUMENT,
            "approval requires an interactive local terminal; MCP clients cannot approve challenges"
                .to_string(),
        ));
    }
    let workspace =
        std::env::current_dir().map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    let root = workspace_storage_root("approvals-v1", &workspace)
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?;
    let path = root.join(format!("{challenge_id}.json"));
    let challenge =
        read_approval_challenge(&root, &path).map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?;
    validate_approval_challenge(
        &challenge,
        "restore-backup",
        challenge["exact_target"].as_str().unwrap_or(""),
    )
    .map_err(|error| (EXIT_FAILED_PREFLIGHT, error))?;
    let required_phrase = challenge["required_phrase"].as_str().ok_or_else(|| {
        (
            EXIT_FAILED_PREFLIGHT,
            "challenge phrase is missing".to_string(),
        )
    })?;
    eprintln!(
        "Requested local approval:\n  Action: {}\n  Target: {}\n",
        challenge["action"].as_str().unwrap_or("unknown"),
        challenge["exact_target"].as_str().unwrap_or("unknown")
    );
    eprint!("Type {required_phrase} to approve, or press Enter to cancel: ");
    io::stderr()
        .flush()
        .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
    let mut response = String::new();
    io::stdin()
        .read_line(&mut response)
        .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
    if response.trim() != required_phrase {
        return Err((
            EXIT_INVALID_ARGUMENT,
            "approval was not confirmed".to_string(),
        ));
    }
    let approved_path = root.join(format!("{challenge_id}.approved"));
    write_new_private_file(&approved_path, b"approved\n")
        .map_err(|error| (EXIT_OUTPUT_CONFLICT, error))?;
    let result = serde_json::json!({
        "ok": true,
        "status": "approved",
        "schema_version": 1,
        "challenge_id": challenge_id,
        "action": challenge["action"],
        "exact_target": challenge["exact_target"]
    });
    if json_output {
        print_json(&result);
    } else {
        println!("Approval recorded. Return to the requesting local MCP client.");
    }
    Ok(())
}

fn read_approval_challenge(root: &Path, path: &Path) -> Result<serde_json::Value, String> {
    let canonical_root = root
        .canonicalize()
        .map_err(|error| format!("approval storage is unavailable: {error}"))?;
    let canonical_path = path
        .canonicalize()
        .map_err(|error| format!("approval challenge is unavailable: {error}"))?;
    if !canonical_path.starts_with(&canonical_root) {
        return Err(
            "approval challenge resolves outside its workspace state directory".to_string(),
        );
    }
    let challenge: serde_json::Value =
        serde_json::from_slice(&std::fs::read(canonical_path).map_err(|error| error.to_string())?)
            .map_err(|error| format!("approval challenge is malformed: {error}"))?;
    if challenge["schema_version"].as_u64() != Some(1)
        || challenge["challenge_id"].as_str() != path.file_stem().and_then(|value| value.to_str())
    {
        return Err("approval challenge metadata does not match its stored ID".to_string());
    }
    Ok(challenge)
}

fn validate_approval_challenge(
    challenge: &serde_json::Value,
    action: &str,
    exact_target: &str,
) -> Result<(), String> {
    if challenge["action"].as_str() != Some(action)
        || challenge["exact_target"].as_str() != Some(exact_target)
    {
        return Err(
            "approval challenge does not match the requested action and exact target".to_string(),
        );
    }
    if exact_target.is_empty()
        || challenge["required_phrase"].as_str()
            != challenge["challenge_id"]
                .as_str()
                .map(|id| format!("UNIVERSAL-APPROVE-{id}"))
                .as_deref()
    {
        return Err("approval challenge metadata is invalid".to_string());
    }
    let expires_at = challenge["expires_at_unix_ms"]
        .as_u64()
        .ok_or_else(|| "approval challenge expiry is missing".to_string())?;
    if unix_time_ms()? >= expires_at {
        return Err("approval challenge has expired".to_string());
    }
    Ok(())
}

fn write_new_private_file(path: &Path, contents: &[u8]) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| format!("could not create private state file: {error}"))?;
    file.write_all(contents)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("could not persist private state file: {error}"))
}

fn approval_marker_is_valid(path: &Path) -> bool {
    std::fs::read(path).is_ok_and(|contents| contents == b"approved\n")
}

fn write_private_file(path: &Path, contents: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "private state file has no parent directory".to_string())?;
    let file_name = path
        .file_name()
        .ok_or_else(|| "private state file has no name".to_string())?
        .to_string_lossy();
    let temporary = parent.join(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        MCP_JOB_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    write_new_private_file(&temporary, contents)?;
    if let Err(error) = replace_private_file(&temporary, path) {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!(
            "could not atomically update private state file: {error}"
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_private_file(source: &Path, destination: &Path) -> std::io::Result<()> {
    std::fs::rename(source, destination)
}

// Audited FFI: see docs/implementation/BUILD_PLAN.md (unsafe audit).
#[allow(unsafe_code)]
#[cfg(windows)]
fn replace_private_file(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "Kernel32")]
    extern "system" {
        #[link_name = "MoveFileExW"]
        fn move_file_ex_w(source: *const u16, destination: *const u16, flags: u32) -> i32;
    }

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    let source = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let destination = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let succeeded = unsafe {
        move_file_ex_w(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if succeeded == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn read_cached_plan(plan_id: &str) -> Result<serde_json::Value, String> {
    if !valid_plan_id(plan_id) {
        return Err("plan_id must be 64 lowercase hexadecimal characters".to_string());
    }

    let cache_root = universal_application::persistent_cache_root()
        .map(|root| root.join("v1"))
        .ok_or_else(|| {
            "plan cache is unavailable: the shared cache directory is not private to the current user"
                .to_string()
        })?;
    let canonical_root = cache_root
        .canonicalize()
        .map_err(|error| format!("plan cache is unavailable: {error}"))?;
    let cached_file = cache_root.join(plan_id).join("plan.json");
    let canonical_file = cached_file
        .canonicalize()
        .map_err(|error| format!("cached plan is unavailable: {error}"))?;
    if !canonical_file.starts_with(&canonical_root) {
        return Err("cached plan resolves outside the plan cache".to_string());
    }

    let file = std::fs::File::open(&canonical_file)
        .map_err(|error| format!("failed to open cached plan: {error}"))?;
    if !file
        .metadata()
        .map_err(|error| format!("failed to inspect cached plan: {error}"))?
        .is_file()
    {
        return Err("cached plan is not a regular file".to_string());
    }
    let mut bytes = Vec::new();
    file.take(MAX_MCP_PLAN_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("failed to read cached plan: {error}"))?;
    if bytes.len() as u64 > MAX_MCP_PLAN_BYTES {
        return Err("cached plan exceeds the 1 MiB limit".to_string());
    }
    let plan: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| format!("cached plan is invalid JSON: {error}"))?;
    if plan["schema_version"] != 1 || plan["plan_id"].as_str() != Some(plan_id) {
        return Err("cached plan identity or schema version does not match".to_string());
    }
    Ok(plan)
}

fn valid_plan_id(plan_id: &str) -> bool {
    plan_id.len() == 64
        && plan_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn mcp_tools() -> serde_json::Value {
    serde_json::json!([
        {
            "name":"universal_get_capabilities",
            "description":"Return implemented local compiler capabilities.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
        },
        {
            "name":"universal_list_projects",
            "description":"List manifest-backed project candidates under the MCP startup directory.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}
        },
        {
            "name":"universal_analyze_project",
            "description":"Analyze a project under the MCP startup directory. Read-only.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}
        },
        {
            "name":"universal_detect_languages",
            "description":"Return detected languages and frameworks with evidence under the MCP startup directory.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}
        },
        {
            "name":"universal_list_targets",
            "description":"List implemented scaffold targets and partial structural conversion pairs.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
        },
        {
            "name":"universal_check_compatibility",
            "description":"Check current partial structural conversion support and explain unsupported pairs.",
            "inputSchema":{"type":"object","properties":{"source":{"type":"string"},"target":{"type":"string"}},"required":["source","target"],"additionalProperties":false}
        },
        {
            "name":"universal_validate_spec",
            "description":"Validate a versioned TOML project architecture spec.",
            "inputSchema":{"type":"object","properties":{"toml":{"type":"string","maxLength":1048576}},"required":["toml"],"additionalProperties":false}
        },
        {
            "name":"universal_create_plan",
            "description":"Create a deterministic read-only plan for supported scaffolds or partial TypeScript DTO conversions.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"},"toml":{"type":"string","maxLength":1048576}},"required":["toml"],"additionalProperties":false}
        },
        {
            "name":"universal_create_conversion_plan",
            "description":"Stable alias for creating an immutable supported conversion plan.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"},"toml":{"type":"string","maxLength":1048576}},"required":["toml"],"additionalProperties":false}
        },
        {
            "name":"universal_get_plan",
            "description":"Retrieve a bounded cached plan by its deterministic plan ID. Pass `path` to bind retrieval to a source tree and reject a plan from another workspace.",
            "inputSchema":{"type":"object","properties":{"plan_id":{"type":"string","pattern":"^[a-f0-9]{64}$"},"path":{"type":"string"}},"required":["plan_id"],"additionalProperties":false}
        },
        {
            "name":"universal_get_ir_summary",
            "description":"Create a supported read-only plan and return its bounded IR and compatibility summary.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"},"toml":{"type":"string","maxLength":1048576}},"required":["toml"],"additionalProperties":false}
        },
        {
            "name":"universal_start_conversion",
            "description":"Start a bounded background conversion into a new directory under the MCP startup root. Version-1 form: DTO and semantic module specs (toml), with optional source_language and installed plugin selectors for module jobs. Version-2 form: outputs (1-32 {id, language, framework?, directory} entries, unique ids, safe relative directories) plus optional sources language IDs instead of toml; generated atomically via the multi-output service. Version-2 jobs reject source_language/plugin selectors. When the client declares the tasks extension the call returns a SEP-2663 task; when toml or output is missing and the client supports elicitation, the server requests them.",
            "inputSchema":{"type":"object","properties":{"source":{"type":"string"},"output":{"type":"string"},"toml":{"type":"string","maxLength":1048576},"outputs":{"type":"array","minItems":1,"maxItems":32,"items":{"type":"object"}},"sources":{"type":"array","items":{"type":"string","enum":["typescript","javascript","python","go","java","rust","c","cpp","csharp","kotlin","dart","swift","scala","zig","php","vbnet","objective-c"]}},"source_language":{"type":"string","enum":["typescript","javascript","python","go","java","rust","c","cpp","csharp","kotlin","dart","swift","scala","zig","php","vbnet","objective-c"]},"frontend_plugin":{"type":"string"},"backend_plugin":{"type":"string"},"dependency_plugin":{"type":"string"},"validator_plugin":{"type":"string"}},"additionalProperties":false}
        },
        {
            "name":"universal_list_jobs",
            "description":"List bounded persisted conversion job metadata scoped to the current workspace.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
        },
        {
            "name":"universal_get_job_status",
            "description":"Poll the state, progress phase, plan, and timing for a conversion job.",
            "inputSchema":{"type":"object","properties":{"job_id":{"type":"string"}},"required":["job_id"],"additionalProperties":false}
        },
        {
            "name":"universal_get_job_result",
            "description":"Retrieve a conversion job's final result or terminal error.",
            "inputSchema":{"type":"object","properties":{"job_id":{"type":"string"}},"required":["job_id"],"additionalProperties":false}
        },
        {
            "name":"universal_cancel_job",
            "description":"Request cancellation before the atomic publish phase; staged outputs are discarded at safe boundaries.",
            "inputSchema":{"type":"object","properties":{"job_id":{"type":"string"}},"required":["job_id"],"additionalProperties":false}
        },
        {
            "name":"universal_preview_changes",
            "description":"Preview bounded file-operation and diagnostic data for a supported plan.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"},"toml":{"type":"string","maxLength":1048576}},"required":["toml"],"additionalProperties":false}
        },
        {
            "name":"universal_approve_plan",
            "description":"Create or inspect a restore approval request. Use exact_target `backup=<canonical absolute path>\\ndestination=<canonical absolute path>`. Approval can only be granted by a user in the interactive local CLI; this tool never receives a token or approves the request.",
            "inputSchema":{"type":"object","properties":{"action":{"type":"string","enum":["restore-backup"]},"exact_target":{"type":"string","minLength":1,"maxLength":4096},"challenge_id":{"type":"string","pattern":"^[a-f0-9]{64}$"}},"additionalProperties":false}
        },
        {
            "name":"universal_retry_job",
            "description":"Retry only a completed failed new-output conversion job.",
            "inputSchema":{"type":"object","properties":{"job_id":{"type":"string"}},"required":["job_id"],"additionalProperties":false}
        },
        {
            "name":"universal_restore_backup",
            "description":"Restore a backup only after a user approves the exact backup and destination through `universal approve <challenge-id>` in the local interactive CLI.",
            "inputSchema":{"type":"object","properties":{"backup_id":{"type":"string","minLength":1,"maxLength":4096},"destination":{"type":"string","minLength":1,"maxLength":4096},"challenge_id":{"type":"string","pattern":"^[a-f0-9]{64}$"}},"required":["backup_id","destination","challenge_id"],"additionalProperties":false}
        },
        {
            "name":"universal_list_dependency_actions",
            "description":"Return planned dependency actions without installing or changing dependencies.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"},"toml":{"type":"string","maxLength":1048576}},"required":["toml"],"additionalProperties":false}
        },
        {
            "name":"universal_install_toolchain",
            "description":"Fail closed; no trusted toolchain installer source is configured.",
            "inputSchema":{"type":"object","properties":{"toolchain_id":{"type":"string"}},"required":["toolchain_id"],"additionalProperties":false}
        },
        {
            "name":"universal_validate_output",
            "description":"Inspect an existing scaffold output without running build or test scripts.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}
        },
        {
            "name":"universal_get_conversion_report",
            "description":"Read bounded manifest, diagnostics, provenance, and Markdown report artifacts from an output directory under the startup root.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}
        },
        {
            "name":"universal_get_sbom",
            "description":"Return the CycloneDX 1.5 SBOM for the embedded locked workspace dependency graph.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
        },
        {
            "name":"universal_get_diagnostics",
            "description":"Return the structured diagnostics artifact from a bounded output report under the startup root.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}
        },
        {
            "name":"universal_get_validation_results",
            "description":"Return the recorded build/test validation statuses and diagnostics from an output manifest under the startup root. Read-only; it never runs a build or test command.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}
        },
        {
            "name":"universal_get_provenance",
            "description":"Return the bounded provenance artifact of one generated output directory under the startup root.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}
        },
        {
            "name":"universal_list_plugins",
            "description":"List built-in generator plugin manifests and conformance status.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
        },
        {
            "name":"universal_get_plugin_info",
            "description":"Retrieve metadata for one registered built-in plugin by ID.",
            "inputSchema":{"type":"object","properties":{"plugin_id":{"type":"string"}},"required":["plugin_id"],"additionalProperties":false}
        },
        {
            "name":"universal_toolchains",
            "description":"Probe installed local toolchain commands without installing dependencies; Flutter is reported as not-probed to avoid implicit SDK bootstrap.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false}
        },
        {
            "name":"universal_compare_projects",
            "description":"Compare manifest/language evidence and bounded file-level changes for two paths under the startup directory.",
            "inputSchema":{"type":"object","properties":{"path_a":{"type":"string"},"path_b":{"type":"string"}},"required":["path_a","path_b"],"additionalProperties":false}
        },
        {
            "name":"universal_parse_typescript",
            "description":"Parse TypeScript/TSX syntax without claiming semantic analysis or conversion.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}
        },
        {
            "name":"universal_list_backups",
            "description":"List UNIVERSAL sibling backup directories under the MCP startup directory.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}
        },
        {
            "name":"universal_history",
            "description":"List bounded persistent scaffold/conversion report history under the MCP startup directory.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}
        },
        {
            "name":"universal_inspect_transactions",
            "description":"Inspect interrupted output transactions under the MCP startup directory without modifying anything. Recovery itself runs in the local CLI with an explicit confirmation.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}
        },
        {
            "name":"universal_get_project_inventory",
            "description":"Read the bounded multi-language project inventory (components, language groups, files, fingerprints) for a workspace path.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"}},"additionalProperties":false}
        },
        {
            "name":"universal_get_compatibility_matrix",
            "description":"Compute the N x M source-group/target compatibility matrix and fail-closed preflight decision for selected targets.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"},"sources":{"type":["string","array"],"items":{"type":"string"}},"targets":{"type":["string","array"],"items":{"type":"string"}}},"additionalProperties":false}
        }
    ])
}

fn run_mcp_doctor(json_output: bool) -> Result<(), (i32, String)> {
    let root = std::env::current_dir()
        .and_then(|path| path.canonicalize())
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    let executable =
        std::env::current_exe().map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    let mut child = std::process::Command::new(executable)
        .args(["mcp", "--stdio"])
        .current_dir(root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| {
            (
                EXIT_FAILED_PREFLIGHT,
                format!("failed to launch MCP stdio: {error}"),
            )
        })?;
    let requests = [
        serde_json::json!({
            "jsonrpc":"2.0",
            "id":1,
            "method":"initialize",
            "params":{
                "protocolVersion":"universal-doctor-unsupported-version",
                "capabilities":{},
                "clientInfo":{"name":"universal-mcp-doctor","version":env!("CARGO_PKG_VERSION")}
            }
        }),
        serde_json::json!({
            "jsonrpc":"2.0",
            "method":"notifications/initialized"
        }),
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"resources/list"}),
        serde_json::json!({"jsonrpc":"2.0","id":4,"method":"prompts/list"}),
        serde_json::json!({"jsonrpc":"2.0","id":5,"method":"resources/templates/list"}),
    ];
    {
        let mut stdin = child.stdin.take().ok_or_else(|| {
            (
                EXIT_INTERNAL_ERROR,
                "MCP doctor could not open child stdin".to_string(),
            )
        })?;
        for request in requests {
            let mut line = serde_json::to_vec(&request)
                .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
            line.push(b'\n');
            stdin
                .write_all(&line)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    if !output.status.success() {
        return Err((
            EXIT_FAILED_PREFLIGHT,
            format!(
                "MCP stdio exited with {}: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    let stdout = String::from_utf8(output.stdout)
        .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
    let responses = stdout
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            (
                EXIT_FAILED_PREFLIGHT,
                format!("MCP stdio returned invalid JSON: {error}"),
            )
        })?;
    if responses.len() != 5
        || responses[0]["id"] != 1
        || responses[0]["result"]["protocolVersion"] != MCP_PROTOCOL_VERSION
        || responses[0]["result"]["capabilities"]["tools"].is_null()
        || responses[0]["result"]["capabilities"]["resources"].is_null()
        || responses[0]["result"]["capabilities"]["prompts"].is_null()
        || responses[1]["id"] != 2
        || responses[2]["id"] != 3
        || responses[3]["id"] != 4
        || responses[4]["id"] != 5
    {
        return Err((
            EXIT_FAILED_PREFLIGHT,
            "MCP stdio handshake or capability discovery did not match the expected protocol"
                .to_string(),
        ));
    }
    let tools = responses[1]["result"]["tools"]
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or_else(|| {
            (
                EXIT_FAILED_PREFLIGHT,
                "MCP stdio returned no tools".to_string(),
            )
        })?;
    let resources = responses[2]["result"]["resources"]
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or_else(|| {
            (
                EXIT_FAILED_PREFLIGHT,
                "MCP stdio returned no resources".to_string(),
            )
        })?;
    let prompts = responses[3]["result"]["prompts"]
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or_else(|| {
            (
                EXIT_FAILED_PREFLIGHT,
                "MCP stdio returned no prompts".to_string(),
            )
        })?;
    let resource_templates = responses[4]["result"]["resourceTemplates"]
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or_else(|| {
            (
                EXIT_FAILED_PREFLIGHT,
                "MCP stdio returned no resource templates".to_string(),
            )
        })?;
    let report = serde_json::json!({
        "ok": true,
        "status": "healthy",
        "schema_version": 1,
        "protocol_version": MCP_PROTOCOL_VERSION,
        "tools": tools.len(),
        "resources": resources.len(),
        "prompts": prompts.len(),
        "resource_templates": resource_templates.len()
    });
    if json_output {
        print_json(&report);
    } else {
        println!(
            "MCP protocol health: OK ({}; {} tools, {} resources, {} resource templates, {} prompts)",
            MCP_PROTOCOL_VERSION,
            tools.len(),
            resources.len(),
            resource_templates.len(),
            prompts.len()
        );
    }
    Ok(())
}

fn read_mcp_resource(server: &McpServer, uri: &str) -> Option<(&'static str, String)> {
    if let Some(job_id) = uri.strip_prefix("universal://jobs/") {
        if job_id.is_empty()
            || !job_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return None;
        }
        let status = server.get_job_status(&serde_json::json!({"job_id":job_id}));
        return (status["ok"].as_bool() == Some(true))
            .then(|| ("application/json", status.to_string()));
    }

    match uri {
        "universal://about/version" => Some((
            "application/json",
            serde_json::json!({
                "schema_version": 1,
                "compiler": env!("CARGO_PKG_VERSION"),
                "mcp_protocol_version": MCP_PROTOCOL_VERSION
            })
            .to_string(),
        )),
        "universal://capabilities" => {
            let pair_ids = partial_conversion_pair_ids();
            Some((
                "application/json",
                serde_json::json!({
                    "schema_version": 1,
                    "project_analysis": true,
                    "structured_spec_validation": true,
                    "semantic_source_conversion": true,
                    "semantic_source_conversion_status": "partial",
                    "locked_dependency_sbom": true,
                    "scaffold_targets": ["react-typescript","python-fastapi"],
                    "partial_structural_conversion_pairs": pair_ids,
                    "mcp_write_operations": server.allow_new_output,
                    "mcp_authorization_source": server.authorization_source,
                    "mcp_authorized_output_roots": server.authorized_output_roots,
                    "mcp_authorization_error": server.authorization_error,
                    "mcp_jobs": true,
                    "mcp_tasks": true,
                    "mcp_job_progress_notifications": true,
                    "mcp_elicitation": true,
                    "mcp_elicitation_requires_protocol": "2026-07-28",
                    "mcp_external_approval": false
                })
                .to_string(),
            ))
        }
        "universal://languages" => Some((
            "application/json",
            serde_json::json!({
                "schema_version": 1,
                "implemented_frontends": implemented_frontends(),
                "languages": [
                    {"id":"typescript","extensions":[".ts",".tsx"],"syntax_parser":true,"semantic_frontend":"partial"},
                    {"id":"javascript","extensions":[".js",".mjs"],"syntax_parser":true,"semantic_frontend":"partial (JSDoc-typed)"},
                    {"id":"python","extensions":[".py"],"syntax_parser":true,"semantic_frontend":"partial"},
                    {"id":"go","extensions":[".go"],"syntax_parser":true,"semantic_frontend":"partial"},
                    {"id":"java","extensions":[".java"],"syntax_parser":true,"semantic_frontend":"partial"},
                    {"id":"rust","extensions":[".rs"],"syntax_parser":false,"semantic_frontend":false},
                    {"id":"swift","extensions":[".swift"],"syntax_parser":false,"semantic_frontend":"partial"},
                    {"id":"kotlin","extensions":[".kt",".kts"],"syntax_parser":false,"semantic_frontend":"partial"},
                    {"id":"dart","extensions":[".dart"],"syntax_parser":false,"semantic_frontend":"partial"},
                    {"id":"scala","extensions":[".scala",".sc"],"syntax_parser":false,"semantic_frontend":"partial"},
                    {"id":"zig","extensions":[".zig"],"syntax_parser":false,"semantic_frontend":"partial"},
                    {"id":"php","extensions":[".php"],"syntax_parser":false,"semantic_frontend":"partial"},
                    {"id":"vbnet","extensions":[".vb"],"syntax_parser":false,"semantic_frontend":"partial"},
                    {"id":"objective-c","extensions":[".m",".mm"],"syntax_parser":false,"semantic_frontend":"partial"},
                    {"id":"csharp","extensions":[".cs"],"syntax_parser":false,"semantic_frontend":false},
                    {"id":"c","extensions":[".c",".h"],"syntax_parser":false,"semantic_frontend":false},
                    {"id":"cpp","extensions":[".cpp",".cc",".cxx",".hpp"],"syntax_parser":false,"semantic_frontend":false}
                ]
            })
            .to_string(),
        )),
        "universal://frameworks" => Some((
            "application/json",
            serde_json::json!({
                "schema_version": 1,
                "detected_from_manifests": ["react","next.js"],
                "scaffold_combinations": [
                    {"language":"typescript","framework":"react","platform":"web","status":"implemented"},
                    {"language":"python","framework":"fastapi","platform":"server","status":"implemented"}
                ],
                "other_framework_conversion": "unsupported"
            })
            .to_string(),
        )),
        "universal://targets" => Some((
            "application/json",
            serde_json::json!({
                "schema_version": 1,
                "targets": [
                    {"id":"react-typescript-scaffold","status":"implemented"},
                    {"id":"python-fastapi-scaffold","status":"implemented"}
                ],
                "module_conversion_targets": module_conversion_targets(),
                "partial_structural_conversion_pairs": partial_conversion_pairs()
            })
            .to_string(),
        )),
        "universal://compatibility-matrix" => Some((
            "application/json",
            serde_json::json!({
                "schema_version": 1,
                "pairs": partial_conversion_pairs(),
                "all_other_pairs": "unsupported"
            })
            .to_string(),
        )),
        "universal://plugins" => Some((
            "application/json",
            serde_json::json!({
                "schema_version": 1,
                "plugins": UniversalApplication.list_plugins(),
                "dynamic_plugins": dynamic_plugins_value().unwrap_or_default()
            })
            .to_string(),
        )),
        "universal://toolchains" => Some((
            "application/json",
            server
                .call_tool("universal_toolchains", &serde_json::Value::Null)
                .to_string(),
        )),
        "universal://diagnostics/reference" => Some((
            "application/json",
            serde_json::json!({
                "schema_version": 1,
                "tool_error": {"ok":false,"code":"stable_error_code","error":"human-readable explanation"},
                "validation_statuses": ["passed","failed","not-run"],
                "severity_levels": ["info","warning","error"]
            })
            .to_string(),
        )),
        "universal://configuration/schema" => Some((
            "application/json",
            serde_json::json!({
                "schema_version": 1,
                "format": "TOML",
                "max_bytes": 1048576,
                "root_fields": ["schema_version","project","targets","output"],
                "project_fields": ["name","mode"],
                "project_modes": ["scaffold","convert","re-architect"],
                "target_roles": ["frontend","backend","shared","database","mobile","desktop","deployment"],
                "target_fields": ["language","framework","platform"],
                "output_fields": ["strategy"],
                "output_strategies": ["new-directory","separate-destination"],
                "unknown_fields": "rejected"
            })
            .to_string(),
        )),
        "universal://support-levels" => Some((
            "application/json",
            serde_json::json!({
                "schema_version": 1,
                "levels": {
                    "implemented": "The declared operation is implemented within its documented scope.",
                    "partial": "Only a constrained subset is supported; diagnostics describe the boundary.",
                    "unsupported": "The requested operation or pair is not implemented.",
                    "unavailable": "The operation depends on capabilities this server does not expose."
                }
            })
            .to_string(),
        )),
        "universal://spec" => Some((
            "text/plain",
            "schema_version = 1\n\n[project]\nname = \"sample\"\nmode = \"scaffold\"\n\n[targets.frontend]\nlanguage = \"typescript\"\nframework = \"react\"\nplatform = \"web\"\n\n[output]\nstrategy = \"new-directory\"\n\n# Partial TypeScript interface to Rust DTO conversion:\n# [project]\n# mode = \"convert\"\n# [targets.backend]\n# language = \"rust\"\n# platform = \"library\"\n"
                .to_string(),
        )),
        "universal://security" | "universal://security/policy" => Some((
            "text/plain",
            if server.allow_new_output {
                "Local-only MCP requests are confined to the startup directory. Explicitly enabled DTO jobs may publish only into new directories under that root; no shell, install, build, test, replacement, or restore operation is exposed.".to_string()
            } else {
                "Local-only analysis. MCP requests are confined to the server startup directory. New-output conversion is disabled; no shell, write, install, build, test, or destructive operation is exposed.".to_string()
            },
        )),
        _ => None,
    }
}

fn decode_mcp_model<T: DeserializeOwned>(
    value: serde_json::Value,
    description: &str,
) -> Result<T, ErrorData> {
    serde_json::from_value(value)
        .map_err(|error| ErrorData::internal_error(format!("invalid {description}: {error}"), None))
}

fn tool_result_response(result: serde_json::Value) -> Result<CallToolResponse, ErrorData> {
    let text = serde_json::to_string_pretty(&result)
        .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
    decode_mcp_model::<CallToolResult>(
        serde_json::json!({
            "content":[{"type":"text","text":text}],
            "structuredContent":result,
            "isError":result["ok"].as_bool() == Some(false)
        }),
        "MCP tool result",
    )
    .map(Into::into)
}

fn mcp_resources() -> serde_json::Value {
    serde_json::json!([
        {"uri":"universal://about/version","name":"UNIVERSAL version","mimeType":"application/json","description":"Compiler, schema, and MCP protocol versions."},
        {"uri":"universal://capabilities","name":"UNIVERSAL capabilities","mimeType":"application/json","description":"Implemented and unimplemented compiler capabilities."},
        {"uri":"universal://languages","name":"UNIVERSAL languages","mimeType":"application/json","description":"Recognized source extensions and parser support boundaries."},
        {"uri":"universal://frameworks","name":"UNIVERSAL frameworks","mimeType":"application/json","description":"Detected frameworks and implemented scaffold combinations."},
        {"uri":"universal://targets","name":"UNIVERSAL targets","mimeType":"application/json","description":"Implemented scaffolds and partial structural conversion pairs."},
        {"uri":"universal://compatibility-matrix","name":"UNIVERSAL compatibility matrix","mimeType":"application/json","description":"Supported partial source-to-target pairs and support limits."},
        {"uri":"universal://plugins","name":"UNIVERSAL plugins","mimeType":"application/json","description":"Built-in plugin manifests."},
        {"uri":"universal://toolchains","name":"UNIVERSAL toolchains","mimeType":"application/json","description":"Local fixed-version toolchain probes."},
        {"uri":"universal://diagnostics/reference","name":"UNIVERSAL diagnostics reference","mimeType":"application/json","description":"Standard tool error and validation-status shapes."},
        {"uri":"universal://configuration/schema","name":"UNIVERSAL configuration schema","mimeType":"application/json","description":"Version 1 TOML specification fields, roles, and limits."},
        {"uri":"universal://support-levels","name":"UNIVERSAL support levels","mimeType":"application/json","description":"Meaning of implemented, partial, unsupported, and unavailable states."},
        {"uri":"universal://spec","name":"UNIVERSAL spec schema","mimeType":"text/plain","description":"Versioned TOML scaffold and supported conversion specification reference."},
        {"uri":"universal://security/policy","name":"UNIVERSAL security policy","mimeType":"text/plain","description":"Local path, output, process, and MCP safety boundaries."},
        {"uri":"universal://security","name":"UNIVERSAL security policy (legacy URI)","mimeType":"text/plain","description":"Compatibility alias for universal://security/policy."}
    ])
}

fn mcp_prompts() -> serde_json::Value {
    serde_json::json!([
        {"name":"universal_migrate_existing_project","description":"Inspect an existing project and plan only a documented supported operation."},
        {"name":"universal_create_project_from_spec","description":"Validate a versioned specification and create only a supported deterministic scaffold."},
        {"name":"universal_compare_conversion_targets","description":"Compare the two partial DTO targets without claiming semantic translation."},
        {"name":"universal_review_conversion_report","description":"Review diagnostics, provenance, and actual validation statuses."},
        {"name":"universal_recover_failed_conversion","description":"Inspect backups and explain the local confirmation-gated recovery flow."},
        {"name":"universal_scaffold","description":"Plan a deterministic scaffold without claiming source translation."},
        {"name":"universal_analyze","description":"Inspect a project and report evidence honestly."},
        {"name":"universal_report_review","description":"Review manifest, diagnostics, and provenance outputs."},
        {"name":"universal_recovery","description":"Review backup inventory and explain safe local restoration."}
    ])
}

fn mcp_prompt(name: &str) -> Option<(&'static str, &'static str)> {
    match name {
        "universal_scaffold" | "universal_create_project_from_spec" => Some((
            "Plan and generate only a supported scaffold.",
            "Analyze the project, validate a schema-version-1 TOML spec, create a deterministic plan, and state that existing source logic is not translated.",
        )),
        "universal_analyze" | "universal_migrate_existing_project" => Some((
            "Analyze local evidence.",
            "Use manifest and extension evidence only. Do not present detection confidence as semantic parsing or conversion support.",
        )),
        "universal_compare_conversion_targets" => Some((
            "Compare only documented conversion targets.",
            "Compare TypeScript interface DTO conversion to Pydantic and Rust. Both are partial structural conversions; unsupported syntax blocks conversion, and neither translates application behavior.",
        )),
        "universal_report_review" | "universal_review_conversion_report" => Some((
            "Review generated reports.",
            "Inspect the manifest, diagnostics, provenance, and Markdown report. Preserve not-run build and test statuses.",
        )),
        "universal_recovery" | "universal_recover_failed_conversion" => Some((
            "Review recovery state.",
            "List backups only. Restoration is destructive and must be requested through the local confirmation-gated CLI; MCP has no restore tool.",
        )),
        _ => None,
    }
}

#[derive(Clone)]
struct McpSdkHandler {
    server: McpServer,
    initialized: Arc<AtomicBool>,
}

impl McpSdkHandler {
    fn ensure_initialized(&self, context: &RequestContext<RoleServer>) -> Result<(), ErrorData> {
        if self.initialized.load(Ordering::Acquire) || context.meta.protocol_version().is_some() {
            Ok(())
        } else {
            Err(ErrorData::invalid_request(
                "server is not initialized",
                None,
            ))
        }
    }

    fn start_conversion_task(
        &self,
        arguments: &serde_json::Value,
        progress_token: Option<ProgressToken>,
        context: &RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let server = self.server.clone();
        let peer = context.peer.clone();
        let arguments = arguments.clone();
        let task = self.server.tasks.spawn(
            TaskOptions::new()
                .with_ttl_ms(MCP_TASK_TTL_MS)
                .with_poll_interval_ms(MCP_TASK_POLL_INTERVAL_MS)
                .with_status_message("conversion queued"),
            move |task_context: TaskContext| -> TaskFuture {
                Box::pin(async move {
                    let progress =
                        progress_token.map(|token| spawn_progress_forwarder(peer, token));
                    let (completion_sender, mut completion_receiver) =
                        tokio::sync::oneshot::channel::<JobCompletion>();
                    let started = server.start_conversion_job_with(
                        &arguments,
                        StartConversionOptions {
                            progress,
                            completion: Some(completion_sender),
                            task_id: Some(task_context.task_id().to_string()),
                        },
                    );
                    if started["ok"].as_bool() != Some(true) {
                        return Err(TaskExit::Error(ErrorData::internal_error(
                            started.to_string(),
                            None,
                        )));
                    }
                    let job_id = started["job_id"].as_str().unwrap_or_default().to_string();
                    let mut cancellation_requested = false;
                    loop {
                        tokio::select! {
                            completion = &mut completion_receiver => {
                                let completion = completion.map_err(|_| {
                                    TaskExit::Error(ErrorData::internal_error(
                                        "conversion job completion channel closed",
                                        None,
                                    ))
                                })?;
                                return task_call_tool_result(completion);
                            }
                            _ = task_context.cancelled(), if !cancellation_requested => {
                                cancellation_requested = true;
                                let _ = server.cancel_job(&serde_json::json!({"job_id": job_id}));
                            }
                        }
                    }
                })
            },
        );
        Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
    }

    fn complete_conversion_arguments(
        &self,
        context: &RequestContext<RoleServer>,
        arguments: &mut serde_json::Value,
        request: &CallToolRequestParams,
    ) -> Result<Option<InputRequiredResult>, serde_json::Value> {
        if let Some(responses) = &request.input_responses {
            let response = responses.get(CONVERSION_INPUT_KEY).ok_or_else(|| {
                error_value("invalid_arguments", "conversion input response is missing")
            })?;
            if response["action"].as_str() != Some("accept") {
                return Err(error_value(
                    "elicitation_declined",
                    "conversion parameters were not provided",
                ));
            }
            let content = &response["content"];
            let target = content["target"].as_str().ok_or_else(|| {
                error_value("invalid_arguments", "elicited conversion target is missing")
            })?;
            let output = content["output"].as_str().ok_or_else(|| {
                error_value("invalid_arguments", "elicited output directory is missing")
            })?;
            let toml = conversion_spec_for_target(target)
                .map_err(|message| error_value("invalid_elicitation", &message))?;
            if !arguments.is_object() {
                *arguments = serde_json::json!({});
            }
            arguments["toml"] = serde_json::Value::String(toml);
            if arguments.get("output").is_none() {
                arguments["output"] = serde_json::Value::String(output.to_string());
            }
            if arguments.get("source").is_none() {
                if let Some(source) = source_from_request_state(request.request_state.as_deref()) {
                    arguments["source"] = serde_json::Value::String(source);
                }
            }
            return Ok(None);
        }
        if arguments.get("toml").is_some() || arguments.get("outputs").is_some() {
            return Ok(None);
        }
        let supports_form = context
            .client_capabilities()
            .and_then(|capabilities| capabilities.elicitation)
            .and_then(|elicitation| elicitation.form)
            .is_some();
        if !supports_form {
            return Err(error_value(
                "invalid_arguments",
                "toml is required as a string because the client does not support form elicitation",
            ));
        }
        let input_required: InputRequiredResult = serde_json::from_value(serde_json::json!({
            "resultType": "input_required",
            "inputRequests": {
                CONVERSION_INPUT_KEY: {
                    "method": "elicitation/create",
                    "params": {
                        "mode": "form",
                        "message": "UNIVERSAL needs the conversion target and output directory to start this job.",
                        "requestedSchema": {
                            "type": "object",
                            "properties": {
                                "target": {
                                    "type": "string",
                                    "title": "Conversion target",
                                    "enum": ["python-pydantic", "rust-struct", "both"]
                                },
                                "output": {
                                    "type": "string",
                                    "title": "New output directory"
                                }
                            },
                            "required": ["target", "output"]
                        }
                    }
                }
            },
            "requestState": conversion_request_state(
                arguments.get("source").and_then(|value| value.as_str())
            )
        }))
        .map_err(|error| {
            error_value(
                "internal_error",
                &format!("invalid elicitation request: {error}"),
            )
        })?;
        Ok(Some(input_required))
    }
}

impl ServerHandler for McpSdkHandler {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources()
            .enable_prompts()
            .enable_tasks()
            .build();
        if let Some(tools) = capabilities.tools.as_mut() {
            tools.list_changed = Some(false);
        }
        if let Some(resources) = capabilities.resources.as_mut() {
            resources.list_changed = Some(false);
        }
        if let Some(prompts) = capabilities.prompts.as_mut() {
            prompts.list_changed = Some(false);
        }
        ServerConfig::new(capabilities)
            .with_protocol_version(ProtocolVersion::V_2025_11_25)
            .with_server_info(Implementation::new("universal", env!("CARGO_PKG_VERSION")))
            .with_instructions(if self.server.allow_new_output {
                "Read-only project analysis and explicitly enabled new-directory DTO conversion jobs are limited to the MCP startup directory."
            } else {
                "Read-only project analysis and scaffold-spec services are limited to the MCP startup directory; new-output conversion is disabled."
            })
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(ProtocolVersion::known_up_to(&ProtocolVersion::V_2026_07_28))
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.ensure_initialized(&context)?;
        decode_mcp_model::<ListToolsResult>(
            serde_json::json!({"tools":mcp_tools()}),
            "MCP tool catalog",
        )
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.ensure_initialized(&context)?;
        let mut arguments = request
            .arguments
            .clone()
            .map(serde_json::Value::Object)
            .unwrap_or(serde_json::Value::Null);
        if request.name == "universal_start_conversion" {
            match self.complete_conversion_arguments(&context, &mut arguments, &request) {
                Ok(Some(input_required)) => {
                    return Ok(CallToolResponse::InputRequired(input_required))
                }
                Ok(None) => {}
                Err(error) => return tool_result_response(error),
            }
        }
        let progress_token = context.meta.get_progress_token();
        let client_supports_tasks = context
            .client_capabilities()
            .is_some_and(|capabilities| capabilities.supports_tasks());
        if request.name == "universal_start_conversion" && client_supports_tasks {
            return self.start_conversion_task(&arguments, progress_token, &context);
        }
        tool_result_response(self.server.call_tool(&request.name, &arguments))
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        self.ensure_initialized(&context)?;
        match self.server.tasks.get_task(&request.task_id) {
            Ok(task) => Ok(GetTaskResult::new(task)),
            Err(error) => match self.server.recovered_task(&request.task_id) {
                Some(task) => Ok(GetTaskResult::new(task)),
                None => Err(ErrorData::invalid_params(
                    format!("task not found: {error}"),
                    None,
                )),
            },
        }
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.ensure_initialized(&context)?;
        self.server
            .tasks
            .update_task(&request.task_id, request.input_responses)
            .map_err(|error| ErrorData::invalid_params(error.to_string(), None))
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.ensure_initialized(&context)?;
        if self.server.tasks.cancel_task(&request.task_id).is_ok() {
            return Ok(());
        }
        self.server
            .cancel_task_job(&request.task_id)
            .map_err(|error| ErrorData::invalid_params(error, None))
    }

    async fn list_resources(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        self.ensure_initialized(&context)?;
        decode_mcp_model::<ListResourcesResult>(
            serde_json::json!({"resources":mcp_resources()}),
            "MCP resource catalog",
        )
    }

    async fn list_resource_templates(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        self.ensure_initialized(&context)?;
        decode_mcp_model::<ListResourceTemplatesResult>(
            serde_json::json!({"resourceTemplates":[{
                "uriTemplate":"universal://jobs/{job_id}",
                "name":"UNIVERSAL job status",
                "mimeType":"application/json",
                "description":"Read-only job metadata scoped to the MCP startup workspace and recoverable after server restart."
            }]}),
            "MCP resource templates",
        )
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        self.ensure_initialized(&context)?;
        let Some((mime, text)) = read_mcp_resource(&self.server, &request.uri) else {
            return Err(ErrorData::resource_not_found("resource not found", None));
        };
        decode_mcp_model::<ReadResourceResult>(
            serde_json::json!({
                "contents":[{"uri":request.uri,"mimeType":mime,"text":text}]
            }),
            "MCP resource contents",
        )
        .map(Into::into)
    }

    async fn list_prompts(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        self.ensure_initialized(&context)?;
        decode_mcp_model::<ListPromptsResult>(
            serde_json::json!({"prompts":mcp_prompts()}),
            "MCP prompt catalog",
        )
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        self.ensure_initialized(&context)?;
        let Some((description, prompt)) = mcp_prompt(&request.name) else {
            return Err(ErrorData::invalid_params("unknown prompt", None));
        };
        decode_mcp_model::<GetPromptResult>(
            serde_json::json!({
                "description":description,
                "messages":[{"role":"user","content":{"type":"text","text":prompt}}]
            }),
            "MCP prompt",
        )
        .map(Into::into)
    }

    async fn on_initialized(&self, _context: NotificationContext<RoleServer>) {
        self.initialized.store(true, Ordering::Release);
    }
}

async fn run_mcp(allow_new_output: bool) -> Result<(), (i32, String)> {
    let root = std::env::current_dir()
        .and_then(|path| path.canonicalize())
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    let server = McpServer::new(root, allow_new_output);
    let transport =
        AsyncRwTransport::<RoleServer, _, _>::new(tokio::io::stdin(), tokio::io::stdout())
            .with_max_line_length(MAX_MCP_MESSAGE_BYTES);
    let running = McpSdkHandler {
        server: server.clone(),
        initialized: Arc::new(AtomicBool::new(false)),
    }
    .serve(transport)
    .await
    .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
    running
        .waiting()
        .await
        .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
    server.cancel_active_jobs();
    while server.active_jobs.load(Ordering::Acquire) > 0 {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    Ok(())
}

const MAX_MCP_MESSAGE_BYTES: usize = 1024 * 1024;

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_root() -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            ".universal-cli-test-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        root.canonicalize().unwrap()
    }

    fn cleanup_workspace_state(namespace: &str, workspace: &Path) {
        let state = workspace_storage_root(namespace, workspace).unwrap();
        if state.exists() {
            std::fs::remove_dir_all(state).unwrap();
        }
    }

    fn locked(name: &str, version: &str, source: Option<&str>) -> LockedPackage {
        LockedPackage {
            name: name.to_string(),
            version: version.to_string(),
            source: source.map(str::to_string),
            checksum: None,
            source_kind: if source.is_some() {
                "registry"
            } else {
                "workspace"
            },
            dependencies: Vec::new(),
            bom_ref: format!("urn:universal:cargo:{name}-{version}"),
        }
    }

    #[test]
    fn sbom_purl_components_are_percent_encoded() {
        assert_eq!(purl_encode_segment("serde", false), "serde");
        assert_eq!(purl_encode_segment("serde_json", false), "serde_json");
        assert_eq!(
            purl_encode_segment("evil@name#frag?query/path%", false),
            "evil%40name%23frag%3Fquery%2Fpath%25"
        );
        assert_eq!(purl_encode_segment("1.2.3", true), "1.2.3");
        assert_eq!(purl_encode_segment("1.2.3:beta", true), "1.2.3:beta");
        assert_eq!(purl_encode_segment("1.2.3:beta", false), "1.2.3%3Abeta");
        assert_eq!(purl_encode_segment("naïve", false), "na%C3%AFve");
        assert_eq!(cargo_purl("a b", "1.0"), "pkg:cargo/a%20b@1.0");
    }

    #[test]
    fn sbom_root_is_the_workspace_package_not_a_name_version_duplicate() {
        let version = env!("CARGO_PKG_VERSION");
        let workspace = locked("universal-cli", version, None);
        let registry = locked(
            "universal-cli",
            version,
            Some("registry+https://github.com/rust-lang/crates.io-index"),
        );
        // A same-name/version registry entry never becomes the root, whatever
        // its position.
        let packages = vec![registry.clone(), workspace.clone()];
        assert_eq!(select_sbom_root(&packages).unwrap(), 1);
        assert_eq!(
            select_sbom_root(std::slice::from_ref(&workspace)).unwrap(),
            0
        );
        // Two workspace entries are ambiguous and refused.
        let duplicates = vec![workspace; 2];
        assert!(select_sbom_root(&duplicates).is_err());
        // No workspace package is an error.
        assert!(select_sbom_root(&[registry]).is_err());
    }

    #[test]
    fn toolchain_doctor_fingerprints_the_resolved_executable() {
        let root = temporary_root();
        let executable = root.join("compiler.exe");
        let contents = b"sample compiler binary";
        std::fs::write(&executable, contents).unwrap();
        let program = if cfg!(windows) {
            "compiler"
        } else {
            "compiler.exe"
        };

        let resolved = resolve_executable_from_path(
            program,
            Some(root.as_os_str()),
            Some(std::ffi::OsStr::new(".EXE;.CMD")),
        )
        .unwrap();
        assert_eq!(resolved, executable.canonicalize().unwrap());

        let identity = executable_identity(Some(&resolved));
        assert_eq!(identity["status"], "fingerprinted");
        assert_eq!(identity["path"], resolved.to_string_lossy().as_ref());
        assert_eq!(
            identity["sha256"],
            format!("{:x}", Sha256::digest(contents))
        );
        assert_eq!(identity["size_bytes"], contents.len() as u64);

        let missing = executable_identity(None);
        assert_eq!(missing["status"], "unavailable");
        assert_eq!(missing["sha256"], serde_json::Value::Null);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn xcode_probe_reports_platform_requirement_without_running_a_command() {
        let report = probe_xcodebuild("-version");
        assert_eq!(report["status"], "platform-unavailable");
        assert_eq!(report["version"], serde_json::Value::Null);
        assert!(report["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("macOS")));
    }

    #[cfg(windows)]
    #[test]
    fn toolchain_path_resolution_does_not_misidentify_command_shims() {
        let root = temporary_root();
        std::fs::write(root.join("npm"), b"shim without an executable extension").unwrap();
        std::fs::write(root.join("npm.cmd"), b"@echo off").unwrap();

        assert!(resolve_executable_from_path(
            "npm",
            Some(root.as_os_str()),
            Some(std::ffi::OsStr::new(".COM;.EXE;.BAT;.CMD"))
        )
        .is_none());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn npm_cli_entry_point_is_resolved_relative_to_node() {
        let root = temporary_root();
        let npm_cli = root
            .join("node_modules")
            .join("npm")
            .join("bin")
            .join("npm-cli.js");
        std::fs::create_dir_all(npm_cli.parent().unwrap()).unwrap();
        std::fs::write(root.join("node.exe"), b"node executable").unwrap();
        std::fs::write(&npm_cli, b"npm cli").unwrap();

        assert_eq!(
            npm_cli_script(&root.join("node.exe")),
            Some(npm_cli.canonicalize().unwrap())
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn npm_is_probed_through_node_without_a_shell() {
        let Some(node_executable) = resolve_executable("node") else {
            return;
        };
        let Some(npm_cli) = npm_cli_script(&node_executable) else {
            return;
        };

        let report = probe_npm_version("--version");
        assert_eq!(report["status"], "detected", "npm probe report: {report}");
        assert_eq!(
            report["executable_identity"]["path"],
            node_executable.to_string_lossy().as_ref(),
            "npm probe report: {report}"
        );
        assert_eq!(
            report["tool_entry_point"]["path"],
            npm_cli.to_string_lossy().as_ref(),
            "npm probe report: {report}"
        );
        assert_eq!(
            report["tool_entry_point"]["sha256"].as_str().map(str::len),
            Some(64)
        );
    }

    #[test]
    fn toolchain_doctor_formats_human_readable_inventory() {
        let report = serde_json::json!({
            "toolchains": {
                "rust": {
                    "status": "detected",
                    "commands": {
                        "rustc": {
                            "status": "detected",
                            "version": "rustc 1.90.0",
                            "executable_identity": {
                                "status": "fingerprinted",
                                "path": "C:/tools/rustc.exe",
                                "sha256": "abc123"
                            }
                        }
                    }
                },
                "dart_flutter": {
                    "status": "partially-probed",
                    "commands": {
                        "flutter": {
                            "status": "not-probed",
                            "version": null,
                            "reason": "probe intentionally skipped"
                        }
                    }
                }
            }
        });

        let output = format_toolchain_report(&report).unwrap();
        assert!(output.starts_with("Local toolchain inventory\n"));
        assert!(output.contains("rust: detected"));
        assert!(output.contains("rustc: detected - rustc 1.90.0"));
        assert!(output.contains("executable: C:/tools/rustc.exe"));
        assert!(output.contains("SHA-256: abc123"));
        assert!(output.contains("flutter: not-probed"));
        assert!(!output.contains('{'));
    }

    #[test]
    fn mcp_plans_rust_dto_conversion_and_reports_partial_pair() {
        let root = temporary_root();
        std::fs::write(
            root.join("models.ts"),
            "export interface User { id: string; }",
        )
        .unwrap();
        let server = McpServer::new(root.clone(), false);
        let compatibility = server.call_tool(
            "universal_check_compatibility",
            &serde_json::json!({"source":"typescript","target":"rust-struct"}),
        );
        assert_eq!(compatibility["status"], "partial");

        let plan = server.call_tool(
            "universal_create_plan",
            &serde_json::json!({
                "toml": "schema_version = 1\n[project]\nname = \"mcp-rust\"\nmode = \"convert\"\n[targets.backend]\nlanguage = \"rust\"\nplatform = \"library\"\n[output]\nstrategy = \"new-directory\"\n"
            }),
        );
        assert_eq!(plan["ok"], true);
        assert_eq!(plan["data"]["compatibility"], "partial");
        assert_eq!(plan["data"]["ir"]["nodes"][0]["language"], "rust");
        assert!(!root.join("backend").exists());
        if let Some(plan_id) = plan["data"]["plan_id"].as_str() {
            let retrieved = server.call_tool(
                "universal_get_plan",
                &serde_json::json!({"plan_id":plan_id,"path":"."}),
            );
            assert_eq!(retrieved["ok"], true);
            assert_eq!(retrieved["data"], plan["data"]);
            let cache = std::env::temp_dir()
                .join(".universal-cache")
                .join("v1")
                .join(plan_id);
            if cache.exists() {
                std::fs::remove_dir_all(cache).unwrap();
            }
        }
        let invalid = server.call_tool(
            "universal_get_plan",
            &serde_json::json!({"plan_id":"../escape"}),
        );
        assert_eq!(invalid["code"], "invalid_arguments");
        cleanup_workspace_state("jobs-v1", &root);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mcp_rejects_paths_outside_its_startup_root() {
        let root = temporary_root();
        let outside = temporary_root();
        let server = McpServer::new(root.clone(), false);
        assert!(server
            .resolve_allowed_path(Some(".."))
            .is_err_and(|error| error.contains("outside")));
        assert!(server
            .read_report(outside.to_str())
            .is_err_and(|error| error.contains("outside")));
        assert!(server
            .resolve_new_output_path(outside.join("generated").to_str().unwrap())
            .is_err_and(|error| error.contains("outside")));
        cleanup_workspace_state("jobs-v1", &root);
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn mcp_report_reader_enforces_artifact_size_limit() {
        let root = temporary_root();
        let output = root.join("output");
        std::fs::create_dir(&output).unwrap();
        std::fs::write(
            output.join("universal.manifest.json"),
            vec![b'x'; 1024 * 1024 + 1],
        )
        .unwrap();
        let server = McpServer::new(root.clone(), false);
        assert!(server
            .read_report(Some("output"))
            .is_err_and(|error| error.contains("1 MiB limit")));
        cleanup_workspace_state("jobs-v1", &root);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mcp_report_reader_includes_the_optional_project_inventory() {
        let root = temporary_root();
        let output = root.join("output");
        std::fs::create_dir(&output).unwrap();
        for (name, contents) in [
            ("universal.manifest.json", "{}"),
            ("diagnostics.json", "[]"),
            ("provenance.json", "{}"),
            ("universal-report.md", "# Report"),
            ("project-inventory.json", "{\"schema_version\":1}"),
        ] {
            std::fs::write(output.join(name), contents).unwrap();
        }
        let server = McpServer::new(root.clone(), false);
        let report = server.read_report(Some("output")).unwrap();
        assert_eq!(
            report["artifacts"]["project-inventory.json"]["schema_version"],
            1
        );
        cleanup_workspace_state("jobs-v1", &root);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mcp_project_comparison_reports_file_changes() {
        let root = temporary_root();
        let first = root.join("first");
        let second = root.join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(first.join("same.txt"), "same").unwrap();
        std::fs::write(second.join("same.txt"), "same").unwrap();
        std::fs::write(first.join("changed.txt"), "old").unwrap();
        std::fs::write(second.join("changed.txt"), "new").unwrap();
        std::fs::write(first.join("removed.txt"), "removed").unwrap();
        std::fs::write(second.join("added.txt"), "added").unwrap();
        let server = McpServer::new(root.clone(), false);

        let comparison = server.call_tool(
            "universal_compare_projects",
            &serde_json::json!({"path_a":"first","path_b":"second"}),
        );

        assert_eq!(comparison["ok"], true);
        assert_eq!(comparison["file_changes"]["added_count"], 1);
        assert_eq!(comparison["file_changes"]["removed_count"], 1);
        assert_eq!(comparison["file_changes"]["modified_count"], 1);
        assert_eq!(comparison["file_changes"]["unchanged_count"], 1);
        assert_eq!(
            comparison["file_changes"]["modified_paths"][0],
            "changed.txt"
        );
        cleanup_workspace_state("jobs-v1", &root);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mcp_conversion_job_runs_to_a_pollable_result() {
        let root = temporary_root();
        let source = root.join("source");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(
            source.join("models.ts"),
            "export interface McpJobModel { id: string; }",
        )
        .unwrap();
        let server = McpServer::new(root.clone(), true);
        assert!(
            server.call_tool("universal_get_capabilities", &serde_json::Value::Null)
                ["mcp_write_operations"]
                .as_bool()
                .unwrap()
        );
        let started = server.call_tool(
            "universal_start_conversion",
            &serde_json::json!({
                "source":"source",
                "output":"generated",
                "toml":"schema_version = 1\n[project]\nname = \"mcp-job\"\nmode = \"convert\"\n[targets.backend]\nlanguage = \"rust\"\nplatform = \"library\"\n[output]\nstrategy = \"new-directory\"\n"
            }),
        );
        assert_eq!(started["ok"], true);
        assert_eq!(started["status"], "started");
        let job_id = started["job_id"].as_str().unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let status = loop {
            let status = server.call_tool(
                "universal_get_job_status",
                &serde_json::json!({"job_id":job_id}),
            );
            let state = status["job"]["status"].as_str().unwrap();
            if matches!(state, "succeeded" | "failed" | "cancelled") {
                break status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "job did not finish before timeout: {status}"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(status["job"]["status"], "succeeded");
        assert_eq!(status["job"]["phase"], "complete");
        assert_eq!(status["job"]["progress_percent"], 100);
        assert!(root.join("generated/backend/models.rs").is_file());

        let result = server.call_tool(
            "universal_get_job_result",
            &serde_json::json!({"job_id":job_id}),
        );
        assert_eq!(result["ok"], true);
        assert_eq!(result["status"], "succeeded");
        assert_eq!(result["result"]["target"], "rust-struct");
        assert_eq!(
            server.call_tool(
                "universal_cancel_job",
                &serde_json::json!({"job_id":job_id})
            )["code"],
            "job_not_cancellable"
        );
        if let Some(plan_id) = status["job"]["plan_id"].as_str() {
            let cache = std::env::temp_dir()
                .join(".universal-cache")
                .join("v1")
                .join(plan_id);
            if cache.exists() {
                std::fs::remove_dir_all(cache).unwrap();
            }
        }
        let job_state = workspace_storage_root("jobs-v1", &root).unwrap();
        remove_dir_all_retrying(&job_state);
        remove_dir_all_retrying(&root);
    }

    /// A finished job's background threads may still be persisting a record while a test
    /// tears down; retry instead of failing on a transient `DirectoryNotEmpty`.
    fn remove_dir_all_retrying(path: &std::path::Path) {
        for attempt in 0..50 {
            match std::fs::remove_dir_all(path) {
                Ok(()) => return,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                Err(error) if attempt == 49 => panic!("could not remove {path:?}: {error}"),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        }
    }

    #[test]
    fn mcp_plugin_info_returns_registered_plugin_metadata() {
        let root = temporary_root();
        let server = McpServer::new(root.clone(), false);
        let result = server.call_tool(
            "universal_get_plugin_info",
            &serde_json::json!({"plugin_id":"universal-typescript-dto-rust"}),
        );

        assert_eq!(result["ok"], true);
        assert_eq!(result["plugin"]["id"], "universal-typescript-dto-rust");
        assert_eq!(result["plugin"]["status"], "partial-implemented");

        let missing = server.call_tool(
            "universal_get_plugin_info",
            &serde_json::json!({"plugin_id":"not-registered"}),
        );
        assert_eq!(missing["code"], "plugin_not_found");
        cleanup_workspace_state("jobs-v1", &root);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mcp_restore_requires_out_of_band_approval_and_restores_the_real_backup() {
        let root = temporary_root();
        let server = McpServer::new(root.clone(), false);
        let backup = root.join(".universal-backup-fixture");
        let destination = root.join("destination");
        std::fs::create_dir(&backup).unwrap();
        std::fs::create_dir(&destination).unwrap();
        std::fs::write(backup.join("restored.txt"), "backup-content").unwrap();
        std::fs::write(destination.join("restored.txt"), "current-content").unwrap();
        let backup = backup.canonicalize().unwrap();
        let destination = destination.canonicalize().unwrap();
        let exact_target = restore_approval_target(&backup, &destination);

        let missing = server.call_tool(
            "universal_restore_backup",
            &serde_json::json!({
                "backup_id":backup,
                "destination":destination
            }),
        );
        assert_eq!(missing["code"], "approval_required");

        let challenge = server.call_tool(
            "universal_approve_plan",
            &serde_json::json!({
                "action":"restore-backup",
                "exact_target":exact_target
            }),
        );
        assert_eq!(challenge["ok"], true);
        assert_eq!(challenge["requires_approval"], true);
        let challenge_id = challenge["approval_challenge"]["challenge_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(challenge["approval_challenge"]
            .get("approval_token")
            .is_none());
        assert!(challenge["approval_challenge"]
            .get("required_phrase")
            .is_none());

        let pending = server.call_tool(
            "universal_approve_plan",
            &serde_json::json!({"challenge_id":challenge_id}),
        );
        assert_eq!(pending["status"], "pending");
        let denied = server.call_tool(
            "universal_restore_backup",
            &serde_json::json!({
                "backup_id":backup,
                "destination":destination,
                "challenge_id":challenge_id
            }),
        );
        assert_eq!(denied["code"], "approval_rejected", "{denied}");
        assert_eq!(
            std::fs::read_to_string(destination.join("restored.txt")).unwrap(),
            "current-content"
        );

        let approval_root = workspace_storage_root("approvals-v1", &root).unwrap();
        write_new_private_file(
            &approval_root.join(format!("{challenge_id}.approved")),
            b"approved\n",
        )
        .unwrap();
        let approved = server.call_tool(
            "universal_approve_plan",
            &serde_json::json!({"challenge_id":challenge_id}),
        );
        assert_eq!(approved["status"], "approved");
        let restored = server.call_tool(
            "universal_restore_backup",
            &serde_json::json!({
                "backup_id":backup,
                "destination":destination,
                "challenge_id":challenge_id
            }),
        );
        assert_eq!(restored["ok"], true, "{restored}");
        assert_eq!(
            std::fs::read_to_string(destination.join("restored.txt")).unwrap(),
            "backup-content"
        );
        std::fs::create_dir(&backup).unwrap();
        std::fs::write(backup.join("restored.txt"), "replayed-content").unwrap();
        let replay = server.call_tool(
            "universal_restore_backup",
            &serde_json::json!({
                "backup_id":backup,
                "destination":destination,
                "challenge_id":challenge_id
            }),
        );
        assert_eq!(replay["code"], "approval_rejected");

        let approval_state = workspace_storage_root("approvals-v1", &root).unwrap();
        std::fs::remove_dir_all(approval_state).unwrap();
        cleanup_workspace_state("jobs-v1", &root);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mcp_inspects_interrupted_transactions_without_modifying_them() {
        let root = temporary_root();
        let destination = root.join("output");
        std::fs::create_dir(&destination).unwrap();
        let staging = root.join(".stage");
        std::fs::create_dir(&staging).unwrap();
        let journal = root.join(".universal-transaction-tx-1.json");
        std::fs::write(
            &journal,
            serde_json::to_vec(&serde_json::json!({
                "schema_version":1,
                "transaction_id":"tx-1",
                "operation":"replace-scaffold",
                "destination":destination,
                "staging":staging,
                "backup":null,
                "phase":"staged",
                "process_id":1,
                "created_at_unix_ms":1
            }))
            .unwrap(),
        )
        .unwrap();
        let server = McpServer::new(root.clone(), false);

        let report = server.call_tool("universal_inspect_transactions", &serde_json::json!({}));

        assert_eq!(report["ok"], true);
        assert_eq!(report["data"]["dry_run"], true);
        assert_eq!(
            report["data"]["recovered"][0]["action"],
            "discarded-staging"
        );
        assert!(staging.exists(), "inspection must not modify the output");
        assert!(journal.exists(), "inspection must keep the journal");
        cleanup_workspace_state("jobs-v1", &root);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mcp_inventory_and_compatibility_matrix_share_application_services() {
        let root = temporary_root();
        std::fs::write(
            root.join("app.ts"),
            "export function answer(): number {\n  return 42;\n}\n",
        )
        .unwrap();
        std::fs::write(
            root.join("service.py"),
            "def add(a: int, b: int) -> int:\n    return a + b\n",
        )
        .unwrap();
        let server = McpServer::new(root.clone(), false);

        let inventory = server.call_tool("universal_get_project_inventory", &serde_json::json!({}));
        assert_eq!(inventory["ok"], true);
        let languages: Vec<&str> = inventory["data"]["language_groups"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|group| group["language"].as_str())
            .collect();
        assert!(languages.contains(&"typescript"));
        assert!(languages.contains(&"python"));

        let matrix = server.call_tool(
            "universal_get_compatibility_matrix",
            &serde_json::json!({"sources": "typescript,python", "targets": ["rust"]}),
        );
        assert_eq!(matrix["ok"], true);
        assert_eq!(matrix["data"]["blocked_cells"], 0);
        assert_eq!(matrix["preflight"]["status"], "compatible");

        // Paths outside the startup workspace stay denied.
        let denied = server.call_tool(
            "universal_get_project_inventory",
            &serde_json::json!({"path": "../outside"}),
        );
        assert_eq!(denied["ok"], false);
        cleanup_workspace_state("jobs-v1", &root);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn active_job_guard_fails_unfinished_job_and_releases_capacity() {
        let root = temporary_root();
        let job_id = "job-interrupted".to_string();
        let job = McpJob {
            id: job_id.clone(),
            task_id: None,
            plan_id: None,
            spec_toml: String::new(),
            v2_request: None,
            plugin_options: ConversionPluginOptions::default(),
            workspace: root.clone(),
            owner_process_id: std::process::id(),
            source: PathBuf::from("source"),
            destination: PathBuf::from("output"),
            status: "running".to_string(),
            phase: "converting".to_string(),
            progress: 25,
            created_at_unix_ms: 1,
            started_at_unix_ms: Some(2),
            completed_at_unix_ms: None,
            source_fingerprint: None,
            cancel_requested: Arc::new(AtomicBool::new(false)),
            result: None,
            error: None,
            persistence_error: None,
        };
        let registry = Arc::new(Mutex::new(BTreeMap::from([(job_id.clone(), job)])));
        let active_jobs = Arc::new(AtomicUsize::new(1));
        let job_resource = read_mcp_resource(
            &McpServer {
                allowed_root: root.clone(),
                jobs: registry.clone(),
                tasks: TaskManager::new(),
                active_jobs: active_jobs.clone(),
                allow_new_output: false,
                authorized_output_roots: None,
                authorization_source: "none",
                authorization_error: None,
            },
            &format!("universal://jobs/{job_id}"),
        )
        .unwrap();
        let job_resource: serde_json::Value = serde_json::from_str(&job_resource.1).unwrap();
        assert_eq!(job_resource["job"]["status"], "running");

        drop(ActiveMcpJobGuard {
            active_jobs: active_jobs.clone(),
            registry: registry.clone(),
            job_id: job_id.clone(),
            completion: None,
        });

        let jobs = registry.lock().unwrap();
        let job = jobs.get(&job_id).unwrap();
        assert_eq!(job.status, "failed");
        assert_eq!(job.phase, "complete");
        assert_eq!(job.error.as_ref().unwrap()["code"], "job_worker_terminated");
        assert_eq!(active_jobs.load(Ordering::Acquire), 0);
        let job_state = workspace_storage_root("jobs-v1", &root).unwrap();
        std::fs::remove_dir_all(job_state).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn persisted_jobs_are_workspace_scoped_and_recover_interrupted_work() {
        let workspace = temporary_root();
        let other_workspace = temporary_root();
        let job_id = "mcp-test-1";
        let job = McpJob {
            id: job_id.to_string(),
            task_id: None,
            plan_id: Some("plan-id".to_string()),
            plugin_options: ConversionPluginOptions::default(),
            v2_request: None,
            spec_toml: "private conversion config".to_string(),
            workspace: workspace.clone(),
            owner_process_id: 0,
            source: workspace.join("source"),
            destination: workspace.join("output"),
            status: "running".to_string(),
            phase: "conversion".to_string(),
            progress: 35,
            created_at_unix_ms: 1,
            started_at_unix_ms: Some(2),
            completed_at_unix_ms: None,
            source_fingerprint: Some("fingerprint".to_string()),
            cancel_requested: Arc::new(AtomicBool::new(false)),
            result: None,
            error: None,
            persistence_error: None,
        };
        persist_mcp_job(&job).unwrap();
        let stored = read_persisted_mcp_job(&workspace, job_id).unwrap().unwrap();
        assert!(stored.get("spec_toml").is_none());
        assert!(!stored.to_string().contains("private conversion config"));
        assert!(read_persisted_mcp_job(&other_workspace, job_id)
            .unwrap()
            .is_none());

        request_mcp_job_cancellation(&workspace, job_id).unwrap();
        assert!(mcp_job_cache_cancelled(&workspace, job_id));
        assert!(!mcp_job_cache_cancelled(&other_workspace, job_id));

        let job_path = workspace_storage_root("jobs-v1", &workspace)
            .unwrap()
            .join(format!("{job_id}.json"));
        let mut cancellation = stored;
        cancellation["status"] = serde_json::json!("cancelling");
        write_private_file(
            &job_path,
            &serde_json::to_vec_pretty(&cancellation).unwrap(),
        )
        .unwrap();
        assert!(mcp_job_cache_cancelled(&workspace, job_id));
        assert!(!mcp_job_cache_cancelled(&other_workspace, job_id));

        assert!(recover_persisted_mcp_jobs(&workspace).is_ok());
        let recovered = McpServer::new(workspace.clone(), false);
        let status = recovered.get_job_status(&serde_json::json!({"job_id":job_id}));
        assert_eq!(status["job"]["status"], "recovered");
        let result = recovered.get_job_result(&serde_json::json!({"job_id":job_id}));
        assert_eq!(result["status"], "recovered");
        assert_eq!(result["error"]["code"], "server_restarted");

        let live_job = McpJob {
            id: "mcp-live-job".to_string(),
            task_id: None,
            plugin_options: ConversionPluginOptions::default(),
            v2_request: None,
            plan_id: None,
            spec_toml: String::new(),
            workspace: workspace.clone(),
            owner_process_id: std::process::id(),
            source: workspace.join("source"),
            destination: workspace.join("live-output"),
            status: "running".to_string(),
            phase: "conversion".to_string(),
            progress: 10,
            created_at_unix_ms: 3,
            started_at_unix_ms: Some(4),
            completed_at_unix_ms: None,
            source_fingerprint: None,
            cancel_requested: Arc::new(AtomicBool::new(false)),
            result: None,
            error: None,
            persistence_error: None,
        };
        persist_mcp_job(&live_job).unwrap();
        assert!(recover_persisted_mcp_jobs(&workspace).is_ok());
        assert_eq!(
            read_persisted_mcp_job(&workspace, "mcp-live-job")
                .unwrap()
                .unwrap()["status"],
            "running"
        );

        let workspace_state = workspace_storage_root("jobs-v1", &workspace).unwrap();
        let other_workspace_state = workspace_storage_root("jobs-v1", &other_workspace).unwrap();
        std::fs::remove_dir_all(workspace_state).unwrap();
        std::fs::remove_dir_all(other_workspace_state).unwrap();
        std::fs::remove_dir_all(workspace).unwrap();
        std::fs::remove_dir_all(other_workspace).unwrap();
    }

    #[test]
    fn mcp_job_cancellation_is_rejected_after_publish_begins() {
        let root = temporary_root();
        let server = McpServer::new(root.clone(), true);
        let cancel_requested = Arc::new(AtomicBool::new(false));
        let created_at = unix_time_ms().unwrap();
        {
            let mut jobs = server.jobs.lock().unwrap();
            jobs.insert(
                "queued-job".to_string(),
                McpJob {
                    id: "queued-job".to_string(),
                    plugin_options: ConversionPluginOptions::default(),
                    v2_request: None,
                    task_id: None,
                    plan_id: None,
                    spec_toml: String::new(),
                    workspace: root.clone(),
                    owner_process_id: std::process::id(),
                    source: root.join("source"),
                    destination: root.join("output"),
                    status: "queued".to_string(),
                    phase: "queued".to_string(),
                    progress: 0,
                    created_at_unix_ms: created_at,
                    started_at_unix_ms: None,
                    completed_at_unix_ms: None,
                    source_fingerprint: None,
                    cancel_requested: cancel_requested.clone(),
                    result: None,
                    error: None,
                    persistence_error: None,
                },
            );
        }
        let cancelled = server.call_tool(
            "universal_cancel_job",
            &serde_json::json!({"job_id":"queued-job"}),
        );
        assert_eq!(cancelled["ok"], true);
        assert_eq!(cancelled["status"], "cancelling");
        assert!(cancel_requested.load(Ordering::Acquire));

        let publish_cancel = Arc::new(AtomicBool::new(false));
        {
            let mut jobs = server.jobs.lock().unwrap();
            let job = jobs.get_mut("queued-job").unwrap();
            job.status = "running".to_string();
            job.phase = "publishing".to_string();
            job.cancel_requested = publish_cancel.clone();
        }
        let rejected = server.call_tool(
            "universal_cancel_job",
            &serde_json::json!({"job_id":"queued-job"}),
        );
        assert_eq!(rejected["code"], "job_not_cancellable");
        assert!(!publish_cancel.load(Ordering::Acquire));
        let job_state = workspace_storage_root("jobs-v1", &root).unwrap();
        std::fs::remove_dir_all(job_state).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn workspace_authorization_confines_mcp_writes_to_authorized_roots() {
        let root = temporary_root();
        std::fs::create_dir_all(root.join(".universal")).unwrap();
        std::fs::create_dir_all(root.join("generated")).unwrap();
        std::fs::write(
            root.join(".universal/authorization.toml"),
            "schema_version = 1\n\n[capabilities]\nnew_output_conversion = true\n\n[output]\nallowed_roots = [\"generated\"]\n",
        )
        .unwrap();

        let server = McpServer::new(root.clone(), false);
        assert!(server.allow_new_output);
        assert_eq!(server.authorization_source, "workspace-config");
        let allowed = server.resolve_new_output_path("generated/out").unwrap();
        assert!(allowed.starts_with(root.join("generated")));
        let denied = server.resolve_new_output_path("elsewhere").unwrap_err();
        assert!(denied.contains("authorized output roots"), "{denied}");

        // The explicit process flag cannot widen a configured restriction.
        let widened = McpServer::new(root.clone(), true);
        assert!(widened.allow_new_output);
        assert!(widened
            .resolve_new_output_path("elsewhere")
            .is_err_and(|error| error.contains("authorized output roots")));

        std::fs::write(
            root.join(".universal/authorization.toml"),
            "schema_version = 1\n\n[capabilities]\nnew_output_conversion = true\n\n[output]\nallowed_roots = [\"../escape\"]\n",
        )
        .unwrap();
        let invalid = McpServer::new(root.clone(), false);
        assert!(!invalid.allow_new_output);
        assert!(invalid.authorization_error.is_some());
        assert_eq!(invalid.authorization_source, "invalid-workspace-config");

        std::fs::write(
            root.join(".universal/authorization.toml"),
            "schema_version = 1\n\n[capabilities]\nunknown_capability = true\n",
        )
        .unwrap();
        let unknown = McpServer::new(root.clone(), false);
        assert!(!unknown.allow_new_output);
        assert!(unknown
            .authorization_error
            .as_deref()
            .is_some_and(|error| error.contains("unknown authorization capability")));

        cleanup_workspace_state("jobs-v1", &root);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn preview_renders_plan_operations_without_writing_output() {
        let root = temporary_root();
        std::fs::write(
            root.join("models.ts"),
            "export interface Preview { id: string; }",
        )
        .unwrap();
        let spec_path = root.join("spec.toml");
        std::fs::write(
            &spec_path,
            "schema_version = 1\n[project]\nname = \"preview\"\nmode = \"convert\"\n[targets.backend]\nlanguage = \"rust\"\nplatform = \"library\"\n[output]\nstrategy = \"new-directory\"\n",
        )
        .unwrap();
        let destination = root.join("generated");

        let prepared = prepare_plan(
            &UniversalApplication,
            Some(root.clone()),
            Some(spec_path.clone()),
            Some(destination.clone()),
            None,
            false,
        )
        .unwrap();
        assert!(!destination.exists(), "preview must not create output");
        let preview = preview_value(&prepared, destination.exists());
        assert_eq!(preview["status"], "previewed");
        assert_eq!(preview["compatibility"], "partial");
        assert_eq!(preview["output_exists"], false);
        assert!(!preview["operations"].as_array().unwrap().is_empty());
        assert!(preview["ir_node_count"].as_u64().unwrap() >= 1);
        let plan_id = prepared.plan.data.plan_id.clone();
        let cache = std::env::temp_dir()
            .join(".universal-cache")
            .join("v1")
            .join(plan_id);
        if cache.exists() {
            std::fs::remove_dir_all(cache).unwrap();
        }

        // An existing destination is reported instead of being treated as a
        // preview failure; conversion itself still refuses to overwrite it.
        std::fs::create_dir(&destination).unwrap();
        let prepared = prepare_plan(
            &UniversalApplication,
            Some(root.clone()),
            Some(spec_path),
            Some(destination.clone()),
            None,
            false,
        )
        .unwrap();
        let preview = preview_value(&prepared, destination.exists());
        assert_eq!(preview["output_exists"], true);
        let plan_id = prepared.plan.data.plan_id.clone();
        let cache = std::env::temp_dir()
            .join(".universal-cache")
            .join("v1")
            .join(plan_id);
        if cache.exists() {
            std::fs::remove_dir_all(cache).unwrap();
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn jobs_result_reports_terminal_state_and_rejects_incomplete_jobs() {
        let succeeded = serde_json::json!({
            "job_id":"job-1","status":"succeeded","result":{"target":"rust-struct"}
        });
        let value = job_result_value("job-1", &succeeded).unwrap();
        assert_eq!(value["ok"], true);
        assert_eq!(value["result"]["target"], "rust-struct");

        let failed = serde_json::json!({
            "job_id":"job-2","status":"failed","error":{"code":"conversion_failed"}
        });
        let value = job_result_value("job-2", &failed).unwrap();
        assert_eq!(value["ok"], false);
        assert_eq!(value["error"]["code"], "conversion_failed");

        let running = serde_json::json!({"job_id":"job-3","status":"running"});
        assert_eq!(
            job_result_value("job-3", &running).unwrap_err().0,
            EXIT_UNSUPPORTED
        );
    }

    #[test]
    fn mcp_jobs_reject_dynamic_plugin_targets_they_cannot_dispatch() {
        let root = temporary_root();
        let source = root.join("source");
        std::fs::create_dir(&source).unwrap();
        std::fs::write(
            source.join("models.ts"),
            "export interface P { id: string; }",
        )
        .unwrap();
        let server = McpServer::new(root.clone(), true);
        let rejected = server.call_tool(
            "universal_start_conversion",
            &serde_json::json!({
                "source":"source",
                "output":"generated",
                "toml":"schema_version = 1\n[project]\nname = \"plugin-job\"\nmode = \"convert\"\n[targets.backend]\nlanguage = \"rust\"\nframework = \"plugin:fixture-plugin\"\nplatform = \"library\"\n[output]\nstrategy = \"new-directory\"\n"
            }),
        );
        assert_eq!(rejected["code"], "plugin_dispatch_unavailable");
        assert!(!root.join("generated").exists());
        cleanup_workspace_state("jobs-v1", &root);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn conversion_plugin_arguments_are_validated_against_the_spec() {
        let module_spec = validate_and_parse(
            "schema_version = 1\n[project]\nname = \"plugin-args\"\nmode = \"convert\"\n[targets.backend]\nlanguage = \"rust\"\nframework = \"module\"\nplatform = \"library\"\n[output]\nstrategy = \"new-directory\"\n",
        )
        .unwrap();
        let dto_spec = validate_and_parse(
            "schema_version = 1\n[project]\nname = \"plugin-args\"\nmode = \"convert\"\n[targets.backend]\nlanguage = \"rust\"\nplatform = \"library\"\n[output]\nstrategy = \"new-directory\"\n",
        )
        .unwrap();

        let options = conversion_plugin_options(
            &serde_json::json!({
                "source_language":"python",
                "dependency_plugin":"resolver",
                "validator_plugin":"validator"
            }),
            &module_spec,
        )
        .unwrap();
        assert_eq!(
            options.source_language,
            Some(SourceLanguageSelection::Python)
        );
        assert_eq!(options.dependency_plugin.as_deref(), Some("resolver"));
        assert_eq!(options.validator_plugin.as_deref(), Some("validator"));

        for (arguments, spec, expected) in [
            (
                serde_json::json!({"source_language":"python","frontend_plugin":"frontend"}),
                &module_spec,
                "invalid_arguments",
            ),
            (
                serde_json::json!({"source_language":"cobol"}),
                &module_spec,
                "invalid_arguments",
            ),
            (
                serde_json::json!({"frontend_plugin":""}),
                &module_spec,
                "invalid_arguments",
            ),
            (
                serde_json::json!({"source_language":"python"}),
                &dto_spec,
                "unsupported_job",
            ),
            (
                serde_json::json!({"validator_plugin":"validator"}),
                &dto_spec,
                "unsupported_job",
            ),
            (
                serde_json::json!({"backend_plugin":"backend"}),
                &module_spec,
                "invalid_arguments",
            ),
        ] {
            let error = conversion_plugin_options(&arguments, spec).unwrap_err();
            assert_eq!(error["code"], expected, "{arguments}: {error}");
        }

        let plugin_spec = validate_and_parse(
            "schema_version = 1\n[project]\nname = \"plugin-args\"\nmode = \"convert\"\n[targets.backend]\nlanguage = \"python\"\nframework = \"plugin:fixture-plugin\"\n[output]\nstrategy = \"new-directory\"\n",
        )
        .unwrap();
        let mismatched = conversion_plugin_options(
            &serde_json::json!({"backend_plugin":"other-plugin"}),
            &plugin_spec,
        )
        .unwrap_err();
        assert_eq!(mismatched["code"], "invalid_arguments");
        let matched = conversion_plugin_options(
            &serde_json::json!({"backend_plugin":"fixture-plugin"}),
            &plugin_spec,
        )
        .unwrap();
        assert_eq!(matched.backend_plugin.as_deref(), Some("fixture-plugin"));
    }

    #[test]
    fn mcp_validation_provenance_and_dependency_tools_read_the_report_bundle() {
        let root = temporary_root();
        let output = root.join("output");
        std::fs::create_dir(&output).unwrap();
        std::fs::write(
            output.join("universal.manifest.json"),
            r#"{"schema_version":1,"status":"converted","operation":"typescript-interface-to-rust-struct","target":"rust-struct","build_status":"passed","test_status":"not-run"}"#,
        )
        .unwrap();
        std::fs::write(
            output.join("diagnostics.json"),
            r#"[{"code":"partial-dto-conversion","severity":"warning"}]"#,
        )
        .unwrap();
        std::fs::write(
            output.join("provenance.json"),
            r#"{"schema_version":1,"operation":"typescript-interface-to-rust-struct"}"#,
        )
        .unwrap();
        std::fs::write(output.join("universal-report.md"), "# Report").unwrap();
        std::fs::write(
            root.join("models.ts"),
            "export interface Reported { id: string; }",
        )
        .unwrap();
        let server = McpServer::new(root.clone(), false);

        let validation = server.call_tool(
            "universal_get_validation_results",
            &serde_json::json!({"path":"output"}),
        );
        assert_eq!(validation["ok"], true);
        assert_eq!(validation["build_status"], "passed");
        assert_eq!(validation["test_status"], "not-run");
        assert_eq!(validation["target"], "rust-struct");
        assert_eq!(
            validation["diagnostics"][0]["code"],
            "partial-dto-conversion"
        );

        let provenance = server.call_tool(
            "universal_get_provenance",
            &serde_json::json!({"path":"output"}),
        );
        assert_eq!(provenance["ok"], true);
        assert_eq!(
            provenance["provenance"]["operation"],
            "typescript-interface-to-rust-struct"
        );

        let dependencies = server.call_tool(
            "universal_list_dependency_actions",
            &serde_json::json!({
                "toml": "schema_version = 1\n[project]\nname = \"deps\"\nmode = \"convert\"\n[targets.backend]\nlanguage = \"rust\"\nplatform = \"library\"\n[output]\nstrategy = \"new-directory\"\n"
            }),
        );
        assert_eq!(dependencies["ok"], true);
        assert_eq!(dependencies["dependency_actions"], serde_json::json!([]));
        assert!(dependencies["dependency_mappings"].is_array());

        let denied = server.call_tool(
            "universal_get_provenance",
            &serde_json::json!({"path":".."}),
        );
        assert_eq!(denied["code"], "provenance_unavailable");
        cleanup_workspace_state("jobs-v1", &root);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn executable_format_inspection_reads_real_headers() {
        let root = temporary_root();
        let cases: Vec<(&str, Vec<u8>, &str, &str)> = vec![
            (
                "tool.exe",
                {
                    let mut bytes = vec![0u8; 70];
                    bytes[..2].copy_from_slice(b"MZ");
                    bytes[0x3c..0x40].copy_from_slice(&64u32.to_le_bytes());
                    bytes[64..68].copy_from_slice(b"PE\0\0");
                    bytes[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
                    bytes
                },
                "pe",
                "x86_64",
            ),
            (
                "tool-elf",
                {
                    let mut bytes = vec![0u8; 20];
                    bytes[..4].copy_from_slice(b"\x7fELF");
                    bytes[4] = 2;
                    bytes[5] = 1;
                    bytes[18..20].copy_from_slice(&0x3eu16.to_le_bytes());
                    bytes
                },
                "elf",
                "x86_64",
            ),
            (
                "tool-macho",
                {
                    let mut bytes = vec![0u8; 8];
                    bytes[..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
                    bytes[4..8].copy_from_slice(&0x0100_000cu32.to_le_bytes());
                    bytes
                },
                "macho",
                "aarch64",
            ),
            (
                "tool-script",
                b"#!/usr/bin/env node\n".to_vec(),
                "script",
                "interpreter",
            ),
            (
                "tool-unknown",
                vec![0x00, 0x01, 0x02, 0x03],
                "unknown",
                "unknown",
            ),
        ];
        for (name, bytes, expected_format, expected_architecture) in cases {
            let path = root.join(name);
            std::fs::write(&path, bytes).unwrap();
            let (format, architecture, _) = inspect_executable_format(&path).unwrap();
            assert_eq!(format, expected_format, "{name}");
            assert_eq!(architecture, expected_architecture, "{name}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn probe_status_classification_distinguishes_missing_from_error() {
        assert_eq!(classify_probe_status("not-detected"), "not-installed");
        assert_eq!(classify_probe_status("probe-failed"), "probe-error");
        assert_eq!(classify_probe_status("detected"), "installed");
        assert_eq!(
            classify_probe_status("version-unavailable"),
            "installed-version-unknown"
        );
        assert_eq!(
            classify_probe_status("platform-unavailable"),
            "platform-unavailable"
        );
    }

    #[test]
    fn executable_provenance_is_labeled_as_inference() {
        let rustup = executable_provenance(Some(Path::new(
            "C:/Users/example/.rustup/toolchains/stable-x86_64-pc-windows-msvc/bin/rustc.exe",
        )));
        assert_eq!(rustup["kind"], "rustup");
        assert_eq!(rustup["confidence"], "inferred-from-executable-path");
        let unknown = executable_provenance(Some(Path::new("C:/tools/compiler.exe")));
        assert_eq!(unknown["kind"], "unknown");
        let missing = executable_provenance(None);
        assert_eq!(missing["confidence"], "not-determined");
    }

    #[test]
    fn rustc_json_diagnostics_are_parsed_for_raw_and_cargo_messages() {
        let stderr = [
            r#"{"message":"mismatched types","code":{"code":"E0308"},"level":"error","spans":[{"file_name":"models.rs","line_start":2,"column_start":5,"line_end":2,"column_end":9,"is_primary":true}]}"#,
            r#"{"reason":"compiler-message","message":{"message":"unused variable","code":null,"level":"warning","spans":[]}}"#,
            r#"{"reason":"compiler-artifact"}"#,
            "not json",
        ]
        .join("\n");
        let diagnostics = parse_rustc_json_diagnostics(&stderr);
        assert_eq!(diagnostics.len(), 2);
        assert_eq!(diagnostics[0]["code"], "E0308");
        assert_eq!(diagnostics[0]["spans"][0]["file_name"], "models.rs");
        assert_eq!(diagnostics[1]["level"], "warning");
    }

    #[test]
    fn text_diagnostics_are_parsed_for_each_backend() {
        let tsc = parse_tsc_diagnostics(
            "src/app.ts(3,7): error TS2322: Type 'string' is not assignable to type 'number'.",
        );
        assert_eq!(tsc.len(), 1);
        assert_eq!(tsc[0]["file_name"], "src/app.ts");
        assert_eq!(tsc[0]["line_start"], 3);
        assert_eq!(tsc[0]["column_start"], 7);

        let python = parse_python_ast_diagnostics(
            "Traceback (most recent call last):\n  File \"backend/models.py\", line 3\n    class Model\nSyntaxError: expected ':'",
        );
        assert_eq!(python.len(), 1);
        assert_eq!(python[0]["file_name"], "backend/models.py");
        assert_eq!(python[0]["line_start"], 3);
        assert_eq!(python[0]["code"], "SyntaxError");

        let go = parse_go_diagnostics("./main.go:10:2: undefined: x");
        assert_eq!(go.len(), 1);
        assert_eq!(go[0]["file_name"], "./main.go");
        assert_eq!(go[0]["line_start"], 10);
        let go_windows = parse_go_diagnostics("C:\\work\\main.go:4:1: syntax error");
        assert_eq!(go_windows[0]["file_name"], "C:\\work\\main.go");
        assert_eq!(go_windows[0]["column_start"], 1);
    }

    #[test]
    fn execution_environment_is_allowlisted() {
        fn environment_of(command: &std::process::Command) -> BTreeMap<String, Option<String>> {
            command
                .get_envs()
                .map(|(key, value)| {
                    (
                        key.to_string_lossy().into_owned(),
                        value.map(|value| value.to_string_lossy().into_owned()),
                    )
                })
                .collect()
        }

        let temporary = std::env::temp_dir().join("universal-environment-test");
        let executable = temporary.join("tool.exe");
        let mut command = std::process::Command::new("tool");
        apply_execution_environment(&mut command, &executable, &temporary, "python");
        let environment = environment_of(&command);
        let temporary_text = temporary.to_string_lossy().into_owned();
        assert_eq!(
            environment.get("TEMP").and_then(|value| value.as_deref()),
            Some(temporary_text.as_str())
        );
        assert_eq!(
            environment
                .get("PYTHONDONTWRITEBYTECODE")
                .and_then(|value| value.as_deref()),
            Some("1")
        );
        assert!(!environment.contains_key("NODE_OPTIONS"));
        assert!(!environment.contains_key("RUSTC_WRAPPER"));
        assert!(environment
            .get("PATH")
            .and_then(|value| value.as_deref())
            .is_some_and(|path| path.contains("universal-environment-test")));

        let mut go_command = std::process::Command::new("go");
        apply_execution_environment(&mut go_command, &executable, &temporary, "go");
        let go_environment = environment_of(&go_command);
        assert_eq!(
            go_environment
                .get("GOTOOLCHAIN")
                .and_then(|value| value.as_deref()),
            Some("local")
        );
        assert_eq!(
            go_environment
                .get("GOPROXY")
                .and_then(|value| value.as_deref()),
            Some("off")
        );
        assert!(go_environment.contains_key("GOCACHE"));
        assert!(go_environment.contains_key("GOPATH"));
    }

    #[test]
    fn go_execution_is_offline_and_environment_isolated() {
        if resolve_executable("go").is_none() {
            return;
        }
        let root = temporary_root();
        std::fs::write(
            root.join("go.mod"),
            "module universal.test/fixture\n\ngo 1.21\n",
        )
        .unwrap();
        std::fs::write(root.join("main.go"), "package main\n\nfunc main() {}\n").unwrap();
        let outcome = run_tool_command(&ToolCommandSpec {
            program: "go",
            arguments: vec!["build".to_string(), "./...".to_string()],
            working_directory: &root,
            timeout: Duration::from_secs(120),
            max_output_bytes: 64 * 1024,
        })
        .unwrap();
        assert!(outcome.success, "go build failed: {}", outcome.stderr);
        assert!(!outcome.timed_out);
        assert!(outcome.executable.is_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn captured_command_enforces_output_limit() {
        let executable = std::env::current_exe().unwrap();
        let mut command = std::process::Command::new(executable);
        command.arg("--list");
        let captured = run_captured_command(command, Duration::from_secs(30), 16).unwrap();
        assert!(captured.stdout_truncated);
        assert!(captured.stdout.len() <= 16);
        assert!(!captured.timed_out);
    }

    #[test]
    fn captured_command_times_out_and_terminates() {
        if resolve_executable("python").is_none() {
            return;
        }
        let mut command = std::process::Command::new("python");
        command.args(["-c", "import time; time.sleep(30)"]);
        let started = Instant::now();
        let captured = run_captured_command(command, Duration::from_millis(150), 1024).unwrap();
        assert!(captured.timed_out);
        assert!(started.elapsed() < Duration::from_secs(20));
    }
}
