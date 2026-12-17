use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use universal_application::UniversalApplication;
use universal_config::{
    example_spec, example_spec_for_targets, read_spec, validate_and_parse, ScaffoldTargets,
};
use universal_project::{
    canonicalize_root, compare_project_files, file_fingerprint, ProjectFileChanges,
};

const EXIT_INVALID_ARGUMENT: i32 = 2;
const EXIT_UNSUPPORTED: i32 = 3;
const EXIT_FAILED_PREFLIGHT: i32 = 4;
const EXIT_OUTPUT_CONFLICT: i32 = 7;
const EXIT_INTERNAL_ERROR: i32 = 10;
const MCP_PROTOCOL_VERSION: &str = "2025-11-25";
const MAX_MCP_JOBS: usize = 64;
const MAX_ACTIVE_MCP_JOBS: usize = 2;
const MAX_MCP_PLAN_BYTES: u64 = 1024 * 1024;
static MCP_JOB_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq, Eq)]
enum McpLifecycle {
    AwaitingInitialize,
    AwaitingInitializedNotification,
    Ready,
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
    Compare(PathBuf, PathBuf, bool),
    Compatibility(String, String),
    SpecValidate(PathBuf, bool),
    Plan(Option<PathBuf>, Option<PathBuf>, Option<PathBuf>, bool),
    Convert(Option<PathBuf>, Option<PathBuf>, Option<PathBuf>, bool),
    Validate(PathBuf, bool, bool, bool, Option<String>),
    Replace(PathBuf, PathBuf, bool, Option<String>),
    Backups(Option<PathBuf>),
    History(Option<PathBuf>),
    Report(Option<PathBuf>, bool),
    JobsList(bool),
    JobsStatus(String, bool),
    JobsCancel(String, bool),
    Approve(String, Option<String>, bool),
    Restore(PathBuf, PathBuf, bool, Option<String>),
    Doctor(bool),
    ToolchainsList,
    ToolchainsDoctor,
    ToolchainsInstall(String),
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
    editor: bool,
}

fn print_help() {
    println!(
        "UNIVERSAL - Deterministic terminal-first project compiler\n\n\
         Usage: universal [COMMAND]\n\n\
         Commands:\n\
           init [path] [--editor]         Create a structured project spec, optionally editing it\n\
           analyze [path] [--json]        Analyze local project evidence\n\
           projects [path] [--json]       List manifest-backed project candidates\n\
           parse [path] [--json]          Syntax-only TypeScript/TSX parse report\n\
           languages | targets | frameworks\n\
           plugins [info <plugin-id>]\n\
           compare <path-a> <path-b> [--json]\n\
           compatibility <source> <target>\n\
           spec validate <file> [--json]\n\
           plan [path] --spec <file> [--output <path>] [--json]\n\
           convert [path] --spec <file> [--output <path>] [--json]\n\
           validate <output-path> [--json]\n\
           validate <output-path> --run --allow-execution --confirm UNIVERSAL-VALIDATE-CONFIRMED\n\
           replace <output-path> --spec <file> --allow-destructive --confirm <text>\n\
           backups [directory]\n\
           history [directory]            List persisted UNIVERSAL reports under a directory\n\
           report [path] [--json]          Read one bounded output report bundle\n\
           jobs list [--json]             List MCP jobs retained for this server process\n\
           jobs status <job-id> [--json]  Get MCP job status\n\
           jobs cancel <job-id> [--json]  Request safe MCP job cancellation\n\
           approve <challenge-id> --confirm <exact-phrase> [--json]\n\
           restore <backup-path> --destination <path> --allow-destructive --confirm <text>\n\
           doctor [--json]\n\
           toolchains list | toolchains doctor\n\
           toolchains install <toolchain-id>  Fail closed; installation requires a separate approved implementation\n\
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
            "--editor" => editor = true,
            "--allow-destructive" => allow_destructive = true,
            "--spec" | "--output" | "--confirm" | "--destination" => {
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
    let editor = parsed.editor;
    let option_path = |key: &str| options.get(key).map(PathBuf::from);
    let command = match command.as_str() {
        "init" => Commands::Init(one_or_zero_positionals(&positionals, "init")?, json, editor),
        "analyze" => Commands::Analyze(one_or_zero_positionals(&positionals, "analyze")?, json),
        "projects" => Commands::Projects(one_or_zero_positionals(&positionals, "projects")?, json),
        "parse" => Commands::Parse(one_or_zero_positionals(&positionals, "parse")?, json),
        "languages" if positionals.is_empty() => Commands::Languages,
        "targets" if positionals.is_empty() => Commands::Targets,
        "frameworks" if positionals.is_empty() => Commands::Frameworks,
        "plugins" if positionals.is_empty() => Commands::Plugins,
        "plugins" if positionals.len() == 2 && positionals[0] == "info" => {
            Commands::PluginInfo(positionals[1].clone())
        }
        "compare" if positionals.len() == 2 => Commands::Compare(
            PathBuf::from(&positionals[0]),
            PathBuf::from(&positionals[1]),
            json,
        ),
        "compatibility" if positionals.len() == 2 => {
            Commands::Compatibility(positionals[0].clone(), positionals[1].clone())
        }
        "spec" if positionals.first().is_some_and(|value| value == "validate") => {
            if positionals.len() != 2 {
                return Err("usage: universal spec validate <file> [--json]".to_string());
            }
            Commands::SpecValidate(PathBuf::from(&positionals[1]), json)
        }
        "plan" => {
            let path = one_or_zero_positionals(&positionals, "plan")?;
            Commands::Plan(path, option_path("--spec"), option_path("--output"), json)
        }
        "convert" => {
            let path = one_or_zero_positionals(&positionals, "convert")?;
            Commands::Convert(path, option_path("--spec"), option_path("--output"), json)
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
            Commands::ToolchainsInstall(positionals[1].clone())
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
        return Err("options --spec and --output are not valid for this command".to_string());
    }
    if !matches!(command, Commands::Mcp { .. }) && stdio {
        return Err("--stdio is valid only for `mcp`".to_string());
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

#[derive(Debug)]
struct LockedPackage {
    name: String,
    version: String,
    checksum: Option<String>,
    source_kind: &'static str,
    dependencies: Vec<String>,
    bom_ref: String,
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
            checksum,
            source_kind,
            dependencies,
        });
    }

    let root_index = packages
        .iter()
        .position(|package| {
            package.name == "universal-cli" && package.version == env!("CARGO_PKG_VERSION")
        })
        .ok_or_else(|| "Cargo.lock does not contain this universal-cli version".to_string())?;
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
            "purl": format!("pkg:cargo/{}@{}", package.name, package.version),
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
        "version": 1,
        "metadata": {
            "component": {
                "type": "application",
                "bom-ref": root_package.bom_ref,
                "name": "universal",
                "version": env!("CARGO_PKG_VERSION"),
                "licenses": [{"license":{"id":env!("CARGO_PKG_LICENSE")}}],
                "purl": format!("pkg:cargo/universal-cli@{}", env!("CARGO_PKG_VERSION"))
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
    let runtime = match tokio::runtime::Builder::new_current_thread().build() {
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
                "implemented_frontends": [],
                "recognizable_extensions": ["c", "cpp", "csharp", "go", "java", "javascript", "kotlin", "python", "rust", "swift", "typescript"],
                "warning": "Extension-based identification is not semantic parsing or conversion support."
            }));
            Ok(())
        }
        Some(Commands::Targets) => {
            print_json(&serde_json::json!({
                "targets": [
                    {"id":"react-typescript-scaffold","kind":"scaffold","language":"typescript","framework":"react","status":"implemented"},
                    {"id":"python-fastapi-scaffold","kind":"scaffold","language":"python","framework":"fastapi","status":"implemented"}
                ],
                "partial_structural_conversion_pairs": [
                    {"source":"typescript-interfaces","target":"python-pydantic","status":"partial"},
                    {"source":"typescript-interfaces","target":"rust-struct","status":"partial"}
                ]
            }));
            Ok(())
        }
        Some(Commands::Frameworks) => {
            println!("Implemented scaffolds: react + typescript; fastapi + python");
            Ok(())
        }
        Some(Commands::Plugins) => {
            print_json(&serde_json::json!({
                "ok": true,
                "status": "listed",
                "schema_version": 1,
                "plugins": app.list_plugins()
            }));
            Ok(())
        }
        Some(Commands::PluginInfo(plugin_id)) => {
            let plugins = app.list_plugins();
            let plugin = plugins
                .into_iter()
                .find(|plugin| plugin.id == plugin_id)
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
        Some(Commands::Compatibility(source, target)) => {
            if source.eq_ignore_ascii_case("typescript")
                && target.eq_ignore_ascii_case("python-pydantic")
            {
                print_json(&serde_json::json!({
                    "ok": true,
                    "status": "partial",
                    "source": source,
                    "target": target,
                    "diagnostic": "Supported only for exported interface declarations with string, number, boolean, primitive arrays, and optional properties. Unsupported properties block conversion."
                }));
                return Ok(());
            }
            if source.eq_ignore_ascii_case("typescript")
                && target.eq_ignore_ascii_case("rust-struct")
            {
                print_json(&serde_json::json!({
                    "ok": true,
                    "status": "partial",
                    "source": source,
                    "target": target,
                    "diagnostic": "Supported only for exported interfaces with string, number, boolean, primitive arrays, and optional properties. Unsupported types or Rust-unrepresentable identifiers block conversion."
                }));
                return Ok(());
            }
            print_json(&serde_json::json!({
                "ok": false,
                "status": "unsupported",
                "source": source,
                "target": target,
                "diagnostic": "No semantics-preserving source-to-target plugin is implemented for this pair."
            }));
            Err((
                EXIT_UNSUPPORTED,
                "unsupported source/target conversion pair".to_string(),
            ))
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
        Some(Commands::Plan(path, spec, output, json)) => run_plan(&app, path, spec, output, json),
        Some(Commands::Convert(path, spec, output, json)) => {
            run_convert(&app, path, spec, output, json)
        }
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
            for name in [
                "universal.manifest.json",
                "diagnostics.json",
                "provenance.json",
                "universal-report.md",
            ] {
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
            let root = std::env::temp_dir()
                .join(".universal-cache")
                .join("jobs-v1");
            let mut jobs = Vec::new();
            if root.is_dir() {
                for entry in std::fs::read_dir(&root)
                    .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?
                    .flatten()
                {
                    if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
                        continue;
                    }
                    if let Ok(bytes) = std::fs::read(entry.path()) {
                        if let Ok(job) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                            jobs.push(job);
                        }
                    }
                }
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
            if !valid_persisted_job_id(&job_id) {
                return Err((EXIT_INVALID_ARGUMENT, "invalid job ID".to_string()));
            }
            let path = std::env::temp_dir()
                .join(".universal-cache")
                .join("jobs-v1")
                .join(format!("{job_id}.json"));
            let bytes = std::fs::read(&path)
                .map_err(|error| (EXIT_FAILED_PREFLIGHT, format!("job unavailable: {error}")))?;
            let output: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
                (
                    EXIT_FAILED_PREFLIGHT,
                    format!("job record malformed: {error}"),
                )
            })?;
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
        Some(Commands::JobsCancel(job_id, json)) => {
            if !valid_persisted_job_id(&job_id) {
                return Err((EXIT_INVALID_ARGUMENT, "invalid job ID".to_string()));
            }
            let path = std::env::temp_dir()
                .join(".universal-cache")
                .join("jobs-v1")
                .join(format!("{job_id}.json"));
            let mut job: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).map_err(|error| {
                    (EXIT_FAILED_PREFLIGHT, format!("job unavailable: {error}"))
                })?)
                .map_err(|error| {
                    (
                        EXIT_FAILED_PREFLIGHT,
                        format!("job record malformed: {error}"),
                    )
                })?;
            if matches!(
                job["status"].as_str(),
                Some("succeeded" | "failed" | "cancelled")
            ) {
                return Err((EXIT_OUTPUT_CONFLICT, "job is already terminal".to_string()));
            }
            job["status"] = serde_json::json!("cancelling");
            job["cancellation_requested"] = serde_json::json!(true);
            std::fs::write(
                &path,
                serde_json::to_vec_pretty(&job)
                    .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?,
            )
            .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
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
        Some(Commands::ToolchainsInstall(toolchain_id)) => Err((
            EXIT_UNSUPPORTED,
            format!(
                "toolchain installation is not implemented for {toolchain_id}; no installer was run"
            ),
        )),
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
    }
    println!("Frameworks:");
    for item in &analysis.frameworks {
        println!("  - {}", item.name);
    }
    println!("Build tools:");
    for item in &analysis.build_tools {
        println!("  - {}", item.name);
    }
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

fn run_plan(
    app: &UniversalApplication,
    path: Option<PathBuf>,
    spec_path: Option<PathBuf>,
    output: Option<PathBuf>,
    json: bool,
) -> Result<(), (i32, String)> {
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
    if destination.exists() {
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
    let plan = app
        .create_plan(&path, &spec)
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    let data = serde_json::json!({
        "ok": plan.ok,
        "status": plan.status,
        "schema_version": plan.data.schema_version,
        "source": analysis.data,
        "spec": spec,
        "output": destination,
        "plan": plan.data
    });
    if json {
        print_json(&data);
    } else {
        println!("Plan status: {}", data["plan"]["status"]);
        println!("Plan ID: {}", data["plan"]["plan_id"]);
        println!("Output: {}", destination.display());
        println!("Compatibility: {}", data["plan"]["compatibility"]);
        if spec.mode == "convert" {
            println!("Warning: Only the supported TypeScript DTO subset is lowered.");
        } else {
            println!("Warning: Existing source logic is not translated by scaffold mode.");
        }
    }
    Ok(())
}

fn run_convert(
    app: &UniversalApplication,
    path: Option<PathBuf>,
    spec_path: Option<PathBuf>,
    output: Option<PathBuf>,
    json: bool,
) -> Result<(), (i32, String)> {
    let spec_path = spec_path.ok_or((EXIT_INVALID_ARGUMENT, "--spec is required".to_string()))?;
    let spec = read_spec(&spec_path).map_err(|error| (EXIT_INVALID_ARGUMENT, error.to_string()))?;
    let base = resolve_path(path);
    if spec.output_strategy == "separate-destination" && output.is_none() {
        return Err((
            EXIT_INVALID_ARGUMENT,
            "--output is required when output.strategy is separate-destination".to_string(),
        ));
    }
    let destination = output.unwrap_or_else(|| default_scaffold_output(&base));
    if spec.mode == "convert" {
        let result = app
            .convert_typescript_dtos_for_spec(&base, &spec, &destination)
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
    let backend = path.join("backend");
    let frontend_present = frontend.join("package.json").is_file();
    let python_backend_present = backend.join("pyproject.toml").is_file();
    let rust_backend_present = backend.join("models.rs").is_file();
    let backend_present = python_backend_present || rust_backend_present;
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
        if confirmation != Some("UNIVERSAL-VALIDATE-CONFIRMED") {
            return Err((
                EXIT_INVALID_ARGUMENT,
                "--confirm UNIVERSAL-VALIDATE-CONFIRMED is required for validation execution"
                    .to_string(),
            ));
        }
        if frontend_present {
            let output = std::process::Command::new("tsc")
                .arg("--noEmit")
                .arg("-p")
                .arg("tsconfig.json")
                .current_dir(&frontend)
                .output();
            match output {
                Ok(output) => {
                    build_status = merge_build_status(
                        &build_status,
                        if output.status.success() {
                            "passed".to_string()
                        } else {
                            "failed".to_string()
                        },
                    );
                    commands.push(serde_json::json!({
                        "name":"tsc",
                        "args":["--noEmit","-p","tsconfig.json"],
                        "exit_code":output.status.code(),
                        "stdout":String::from_utf8_lossy(&output.stdout).trim(),
                        "stderr":String::from_utf8_lossy(&output.stderr).trim()
                    }));
                }
                Err(error) => {
                    build_status = merge_build_status(&build_status, "toolchain-missing");
                    commands.push(serde_json::json!({
                        "name":"tsc",
                        "args":["--noEmit","-p","tsconfig.json"],
                        "error":error.to_string()
                    }));
                }
            }
        }
        if rust_backend_present {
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
            let output = std::process::Command::new("rustc")
                .args([
                    "--edition=2021",
                    "--crate-type=lib",
                    "--emit=metadata",
                    "--crate-name=universal_validation",
                    "--out-dir",
                ])
                .arg(&temporary_output)
                .arg("models.rs")
                .current_dir(&backend)
                .output();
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
            match output {
                Ok(output) => {
                    build_status = merge_build_status(
                        &build_status,
                        if output.status.success() {
                            "passed"
                        } else {
                            "failed"
                        },
                    );
                    commands.push(serde_json::json!({
                        "name":"rustc",
                        "args":["--edition=2021","--crate-type=lib","--emit=metadata","--crate-name=universal_validation","--out-dir","<temporary-directory>","models.rs"],
                        "exit_code":output.status.code(),
                        "stdout":String::from_utf8_lossy(&output.stdout).trim(),
                        "stderr":String::from_utf8_lossy(&output.stderr).trim()
                    }));
                }
                Err(error) => {
                    build_status = merge_build_status(&build_status, "toolchain-missing");
                    commands.push(serde_json::json!({
                        "name":"rustc",
                        "args":["--edition=2021","--crate-type=lib","--emit=metadata","--crate-name=universal_validation","--out-dir","<temporary-directory>","models.rs"],
                        "error":error.to_string()
                    }));
                }
            }
        }
        if python_backend_present {
            let output = std::process::Command::new("python")
                .args(["-m", "compileall", "-q", "backend"])
                .current_dir(path)
                .output();
            match output {
                Ok(output) => {
                    build_status = merge_build_status(
                        &build_status,
                        if output.status.success() {
                            "passed".to_string()
                        } else {
                            "failed".to_string()
                        },
                    );
                    commands.push(serde_json::json!({
                        "name":"python",
                        "args":["-m","compileall","-q","backend"],
                        "exit_code":output.status.code(),
                        "stdout":String::from_utf8_lossy(&output.stdout).trim(),
                        "stderr":String::from_utf8_lossy(&output.stderr).trim()
                    }));
                }
                Err(error) => {
                    build_status = merge_build_status(&build_status, "toolchain-missing");
                    commands.push(serde_json::json!({
                        "name":"python",
                        "args":["-m","compileall","-q","backend"],
                        "error":error.to_string()
                    }));
                }
            }
        }
    }
    let checks_found = !commands.is_empty();
    let result = serde_json::json!({
        "ok": true,
        "status": "inspected",
        "schema_version": 1,
        "build_status": build_status,
        "test_status": test_status,
        "frontend_present": frontend_present,
        "backend_present": backend_present,
        "rust_backend_present": rust_backend_present,
        "python_backend_present": python_backend_present,
        "toolchains": {
            "rust": if rust_backend_present {
                version_of("rustc", "--version")
            } else {
                Some("not-required".to_string())
            },
            "node":node,
            "npm":npm,
            "python":python
        },
        "commands": commands,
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
        println!(
            "{}",
            serde_json::to_string_pretty(&value)
                .unwrap_or_else(|error| { format!("JSON formatting error: {error}") })
        );
    }
    Ok(())
}

fn toolchains_value() -> serde_json::Value {
    let toolchains = toolchain_report();
    serde_json::json!({
        "schema_version": 1,
        "rust": toolchains["rust"]["commands"]["rustc"]["version"],
        "node": toolchains["javascript_typescript"]["commands"]["node"]["version"],
        "npm": toolchains["javascript_typescript"]["commands"]["npm"]["version"],
        "python": toolchains["python"]["commands"]["python"]["version"],
        "toolchains": toolchains
    })
}

fn probe_toolchain(commands: &[(&str, &str)]) -> serde_json::Value {
    let commands = commands
        .iter()
        .map(|(name, argument)| ((*name).to_string(), probe_version(name, argument)))
        .collect::<BTreeMap<_, _>>();
    let status = if commands
        .values()
        .any(|command| command["status"] == "detected")
    {
        "detected"
    } else if commands
        .values()
        .any(|command| command["status"] == "probe-failed")
    {
        "probe-failed"
    } else if commands
        .values()
        .any(|command| command["status"] == "version-unavailable")
    {
        "version-unavailable"
    } else {
        "not-detected"
    };
    serde_json::json!({"status":status,"commands":commands})
}

fn toolchain_report() -> serde_json::Value {
    let dart = probe_toolchain(&[("dart", "--version")]);
    let dart_flutter = serde_json::json!({
        "status": "partially-probed",
        "commands": {
            "dart": dart["commands"]["dart"],
            "flutter": {
                "status": "not-probed",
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
        "dart_flutter": dart_flutter
    })
}

fn probe_version(program: &str, argument: &str) -> serde_json::Value {
    let output = match std::process::Command::new(program).arg(argument).output() {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return serde_json::json!({"status":"not-detected","version":null})
        }
        Err(error) => {
            return serde_json::json!({
                "status":"probe-failed",
                "version":null,
                "diagnostic":error.to_string()
            })
        }
    };
    if !output.status.success() {
        let detail = if output.stderr.is_empty() {
            String::from_utf8_lossy(&output.stdout)
        } else {
            String::from_utf8_lossy(&output.stderr)
        };
        let diagnostic = detail.trim().chars().take(256).collect::<String>();
        return serde_json::json!({
            "status":"probe-failed",
            "version":null,
            "exit_code":output.status.code(),
            "diagnostic":diagnostic
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let version = if stdout.trim().is_empty() {
        String::from_utf8_lossy(&output.stderr)
    } else {
        stdout
    }
    .trim()
    .chars()
    .take(512)
    .collect::<String>();
    if version.is_empty() {
        serde_json::json!({"status":"version-unavailable","version":null})
    } else {
        serde_json::json!({"status":"detected","version":version})
    }
}

fn version_of(program: &str, argument: &str) -> Option<String> {
    std::process::Command::new(program)
        .arg(argument)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| {
            let stdout = String::from_utf8_lossy(&output.stdout);
            if stdout.trim().is_empty() {
                String::from_utf8_lossy(&output.stderr).trim().to_string()
            } else {
                stdout.trim().to_string()
            }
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
    println!("  2. Create a project from a structured scaffold spec");
    println!("  3. Choose a different project");
    let action =
        prompt_line("Selection [1]: ", Some("1")).map_err(|error| (EXIT_INTERNAL_ERROR, error))?;
    match action.as_str() {
        "1" => Ok(()),
        "3" => {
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
        "2" => {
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
        _ => Err((EXIT_INVALID_ARGUMENT, "select 1, 2, or 3".to_string())),
    }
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

struct McpJob {
    id: String,
    plan_id: Option<String>,
    spec_toml: String,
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
            "plan_id": self.plan_id,
            "spec_toml": self.spec_toml,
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
            "error": self.error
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

fn mcp_job_cache_cancelled(id: &str) -> bool {
    let path = std::env::temp_dir()
        .join(".universal-cache")
        .join("jobs-v1")
        .join(format!("{id}.json"));
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|job| {
            job.get("status")
                .and_then(|value| value.as_str())
                .map(|status| status == "cancelling")
        })
        .unwrap_or(false)
}
fn run_conversion_job(
    registry: McpJobRegistry,
    active_jobs: Arc<AtomicUsize>,
    id: String,
    source: PathBuf,
    spec: universal_core::ArchitectureSpec,
    destination: PathBuf,
    cancel_requested: Arc<AtomicBool>,
) {
    let _active_guard = ActiveMcpJobGuard {
        active_jobs,
        registry: registry.clone(),
        job_id: id.clone(),
    };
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
    if cancel_requested.load(Ordering::Acquire) || mcp_job_cache_cancelled(&id) {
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
    let plan = match UniversalApplication.create_plan(&source, &spec) {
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
    if cancel_requested.load(Ordering::Acquire) || mcp_job_cache_cancelled(&id) {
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
    update_mcp_job(&registry, &id, |job| {
        job.plan_id = Some(plan.data.plan_id.clone());
        job.source_fingerprint = Some(plan.data.source_fingerprint.clone());
        if !job.cancel_requested.load(Ordering::Acquire) {
            job.status = "running".to_string();
            job.phase = "conversion".to_string();
            job.progress = 30;
        }
    });
    if cancel_requested.load(Ordering::Acquire) || mcp_job_cache_cancelled(&id) {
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
    let conversion = UniversalApplication
        .convert_typescript_dtos_for_spec_cancellable_with_fingerprint(
            &source,
            &spec,
            &destination,
            &plan.data.source_fingerprint,
            || cancel_requested.load(Ordering::Acquire) || mcp_job_cache_cancelled(&publish_id),
            || {
                update_mcp_job(&publish_registry, &publish_id, |job| {
                    job.phase = "publishing".to_string();
                    job.progress = 90;
                });
            },
        );
    match conversion {
        Ok(result) => {
            let data = result.data;
            let summary = serde_json::json!({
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
            });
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

fn read_persisted_mcp_job(id: &str) -> Option<serde_json::Value> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return None;
    }
    let root = std::env::temp_dir()
        .join(".universal-cache")
        .join("jobs-v1");
    let canonical_root = root.canonicalize().ok()?;
    let path = root.join(format!("{id}.json"));
    let canonical_path = path.canonicalize().ok()?;
    if !canonical_path.starts_with(&canonical_root) {
        return None;
    }
    serde_json::from_slice(&std::fs::read(canonical_path).ok()?).ok()
}

fn persist_mcp_job(job: &McpJob) {
    let root = std::env::temp_dir()
        .join(".universal-cache")
        .join("jobs-v1");
    if std::fs::create_dir_all(&root).is_err() {
        return;
    }
    if let Ok(value) = job.status_value() {
        let path = root.join(format!("{}.json", job.id));
        let _ = std::fs::write(
            &path,
            serde_json::to_vec_pretty(&value).unwrap_or_else(|_| b"{}".to_vec()),
        );
    }
}

fn update_mcp_job(registry: &McpJobRegistry, id: &str, update: impl FnOnce(&mut McpJob)) {
    match registry.lock() {
        Ok(mut jobs) => {
            if let Some(job) = jobs.get_mut(id) {
                update(job);
                persist_mcp_job(job);
            } else {
                eprintln!("MCP job registry lost active job {id}");
            }
        }
        Err(_) => eprintln!("MCP job registry lock was poisoned while updating {id}"),
    }
}

struct McpServer {
    allowed_root: PathBuf,
    jobs: McpJobRegistry,
    active_jobs: Arc<AtomicUsize>,
    allow_new_output: bool,
}

impl McpServer {
    fn new(allowed_root: PathBuf, allow_new_output: bool) -> Self {
        Self {
            allowed_root,
            jobs: Arc::new(Mutex::new(BTreeMap::new())),
            active_jobs: Arc::new(AtomicUsize::new(0)),
            allow_new_output,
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
        Ok(destination)
    }

    fn start_conversion_job(&self, arguments: &serde_json::Value) -> serde_json::Value {
        if !self.allow_new_output {
            return error_value(
                "write_disabled",
                "MCP new-output conversion is disabled; restart with --allow-new-output to enable it",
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

        if self.active_jobs.fetch_add(1, Ordering::AcqRel) >= MAX_ACTIVE_MCP_JOBS {
            self.active_jobs.fetch_sub(1, Ordering::AcqRel);
            return error_value(
                "job_capacity",
                "the maximum number of concurrent MCP jobs is already running",
            );
        }
        let job_id = format!(
            "mcp-{}-{}",
            std::process::id(),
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
            plan_id: None,
            spec_toml: toml.to_string(),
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
        if let Ok(jobs) = self.jobs.lock() {
            if let Some(job) = jobs.get(&job_id) {
                persist_mcp_job(job);
            }
        }

        let registry = self.jobs.clone();
        let active_jobs = self.active_jobs.clone();
        let worker_id = job_id.clone();
        let worker_cancel = cancel_requested.clone();
        let worker_destination = destination.clone();
        let destination_display = destination.to_string_lossy().to_string();
        let spawn = std::thread::Builder::new()
            .name(format!("universal-{job_id}"))
            .spawn(move || {
                run_conversion_job(
                    registry,
                    active_jobs,
                    worker_id,
                    source,
                    spec,
                    worker_destination,
                    worker_cancel,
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
                let root = std::env::temp_dir()
                    .join(".universal-cache")
                    .join("jobs-v1");
                if let Ok(entries) = std::fs::read_dir(&root) {
                    for entry in entries.flatten().take(MAX_MCP_JOBS) {
                        if entry.path().extension().and_then(|value| value.to_str()) != Some("json")
                        {
                            continue;
                        }
                        if let Ok(bytes) = std::fs::read(entry.path()) {
                            if let Ok(job) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                                let id = job["job_id"].as_str();
                                if id.is_some_and(|id| {
                                    !summaries
                                        .iter()
                                        .any(|item| item["job_id"].as_str() == Some(id))
                                }) {
                                    summaries.push(job);
                                }
                            }
                        }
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
            None => match read_persisted_mcp_job(id) {
                Some(job) => serde_json::json!({
                    "ok": true,
                    "status": "retrieved",
                    "schema_version": 1,
                    "job": job
                }),
                None => error_value("job_not_found", "job ID is unknown or has expired"),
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
        let Some(job) = jobs.get(id) else {
            return error_value("job_not_found", "job ID is unknown or has expired");
        };
        match job.status.as_str() {
            "succeeded" => serde_json::json!({
                "ok": true,
                "status": "succeeded",
                "schema_version": 1,
                "job_id": id,
                "result": job.result
            }),
            "failed" | "cancelled" => serde_json::json!({
                "ok": false,
                "status": job.status,
                "schema_version": 1,
                "job_id": id,
                "error": job.error
            }),
            _ => error_value("job_incomplete", "job has no final result yet"),
        }
    }

    fn retry_job(&self, arguments: &serde_json::Value) -> serde_json::Value {
        let Some(id) = arguments.get("job_id").and_then(|value| value.as_str()) else {
            return error_value("invalid_arguments", "job_id is required as a string");
        };
        let (source, destination, spec_toml) = match self.jobs.lock() {
            Ok(jobs) => match jobs.get(id) {
                Some(job) if job.status == "failed" && job.phase == "complete" => (
                    job.source.clone(),
                    job.destination.clone(),
                    job.spec_toml.clone(),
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
        self.start_conversion_job(&serde_json::json!({
            "source": source.to_string_lossy(),
            "output": destination.strip_prefix(&self.allowed_root)
                .unwrap_or(&destination)
                .to_string_lossy(),
            "toml": spec_toml
        }))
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
        job.cancel_requested.store(true, Ordering::Release);
        job.status = "cancelling".to_string();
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
                        job.cancel_requested.store(true, Ordering::Release);
                        job.status = "cancelling".to_string();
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
        let mut total_bytes = 0u64;
        let mut artifacts = serde_json::Map::new();
        for name in REPORT_FILES {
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
            if total_bytes > REPORT_FILES.len() as u64 * MAX_REPORT_FILE_BYTES {
                return Err("report artifacts exceed the 4 MiB total limit".to_string());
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
        match read_cached_plan(plan_id) {
            Ok(plan) => serde_json::json!({
                "ok": true,
                "status": "retrieved",
                "schema_version": 1,
                "data": plan
            }),
            Err(error) => error_value("plan_unavailable", &error),
        }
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
                        "operations": plan["data"]["operations"],
                        "diagnostics": plan["data"]["diagnostics"]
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
                if let (Some(challenge_id), Some(approval_token)) = (
                    arguments
                        .get("challenge_id")
                        .and_then(|value| value.as_str()),
                    arguments
                        .get("approval_token")
                        .and_then(|value| value.as_str()),
                ) {
                    return match consume_approval_challenge(challenge_id, approval_token) {
                        Ok(challenge) => serde_json::json!({
                            "ok": true,
                            "status": "approved",
                            "schema_version": 1,
                            "approval_challenge": challenge
                        }),
                        Err(error) => error_value("approval_rejected", &error),
                    };
                }
                if target.is_empty() {
                    return error_value("invalid_arguments", "exact_target is required");
                }
                match create_approval_challenge(action, target) {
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
                    return error_value(
                        "approval_required",
                        "challenge_id and approval_token are required",
                    );
                };
                let Some(approval_token) = arguments
                    .get("approval_token")
                    .and_then(|value| value.as_str())
                else {
                    return error_value(
                        "approval_required",
                        "challenge_id and approval_token are required",
                    );
                };
                let challenge = match consume_approval_challenge(challenge_id, approval_token) {
                    Ok(challenge) => challenge,
                    Err(error) => return error_value("approval_rejected", &error),
                };
                if challenge["action"].as_str() != Some("restore-backup") {
                    return error_value(
                        "approval_rejected",
                        "approval challenge is for a different action",
                    );
                }
                let backup = match self.resolve_allowed_path(Some(backup_id)) {
                    Ok(path) => path,
                    Err(error) => return error_value("path_denied", &error),
                };
                let destination = match self.resolve_allowed_path(Some(destination)) {
                    Ok(path) => path,
                    Err(error) => return error_value("path_denied", &error),
                };
                let required_phrase = challenge["required_phrase"]
                    .as_str()
                    .unwrap_or("UNIVERSAL-RESTORE-CONFIRMED");
                match UniversalApplication.restore_backup(&backup, &destination, required_phrase) {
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
                        "message": "No dependency installation action is implemented."
                    })
                } else {
                    plan
                }
            }
            "universal_install_toolchain" => error_value(
                "approval_required",
                "toolchain installation is not implemented and requires separate approval",
            ),
            "universal_get_capabilities" => serde_json::json!({
                "schema_version": 1,
                "compiler": env!("CARGO_PKG_VERSION"),
                "interfaces": ["cli", "mcp-stdio"],
                "project_analysis": true,
                "structured_spec_validation": true,
                "locked_dependency_sbom": true,
                "scaffold_targets": ["react-typescript", "python-fastapi"],
                "semantic_source_conversion": false,
                "mcp_features": ["bounded-jobs", "job-polling", "safe-boundary-cancellation"],
                "partial_structural_conversion_pairs": [
                    "typescript->python-pydantic",
                    "typescript->rust-struct"
                ],
                "mcp_write_operations": self.allow_new_output
            }),
            "universal_list_targets" => serde_json::json!({
                "schema_version": 1,
                "targets": [
                    {"id":"react-typescript-scaffold","kind":"scaffold","status":"implemented"},
                    {"id":"python-fastapi-scaffold","kind":"scaffold","status":"implemented"}
                ],
                "partial_structural_conversion_pairs": [
                    {"source":"typescript-interfaces","target":"python-pydantic","status":"partial"},
                    {"source":"typescript-interfaces","target":"rust-struct","status":"partial"}
                ]
            }),
            "universal_list_plugins" => serde_json::json!({
                "ok": true,
                "status": "listed",
                "schema_version": 1,
                "plugins": UniversalApplication.list_plugins()
            }),
            "universal_get_plugin_info" => {
                let plugin_id = arguments.get("plugin_id").and_then(|value| value.as_str());
                match plugin_id {
                    Some(plugin_id) => match UniversalApplication
                        .list_plugins()
                        .into_iter()
                        .find(|plugin| plugin.id == plugin_id)
                    {
                        Some(plugin) => serde_json::json!({
                            "ok": true,
                            "status": "retrieved",
                            "schema_version": 1,
                            "plugin": plugin
                        }),
                        None => error_value("plugin_not_found", "plugin is not registered"),
                    },
                    None => error_value("invalid_arguments", "plugin_id is required as a string"),
                }
            }
            "universal_check_compatibility" => {
                let source = arguments.get("source").and_then(|value| value.as_str());
                let target = arguments.get("target").and_then(|value| value.as_str());
                match (source, target) {
                    (Some(source), Some(target)) => serde_json::json!({
                        "schema_version": 1,
                        "status": if source.eq_ignore_ascii_case("typescript")
                            && (target.eq_ignore_ascii_case("python-pydantic")
                                || target.eq_ignore_ascii_case("rust-struct")) {
                            "partial"
                        } else {
                            "unsupported"
                        },
                        "source": source,
                        "target": target,
                        "diagnostic": if source.eq_ignore_ascii_case("typescript")
                            && target.eq_ignore_ascii_case("python-pydantic") {
                            "Supported only for exported interfaces with primitive string, number, boolean, and primitive array properties."
                        } else if source.eq_ignore_ascii_case("typescript")
                            && target.eq_ignore_ascii_case("rust-struct") {
                            "Supported only for exported interfaces with primitive string, number, boolean, primitive arrays, and optional properties. Unsupported types or Rust-unrepresentable identifiers block conversion."
                        } else {
                            "No semantics-preserving source-to-target conversion plugin is implemented."
                        }
                    }),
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
                serde_json::json!({
                    "ok": true,
                    "status": "inspected",
                    "schema_version": 1,
                    "build_status": "not-run",
                    "test_status": "not-run",
                    "frontend_present": path.join("frontend").join("package.json").is_file(),
                    "python_backend_present": path.join("backend").join("pyproject.toml").is_file(),
                    "rust_backend_present": path.join("backend").join("models.rs").is_file(),
                    "backend_present": path.join("backend").join("pyproject.toml").is_file()
                        || path.join("backend").join("models.rs").is_file(),
                    "toolchains": {
                        "rust": version_of("rustc", "--version"),
                        "node": version_of("node", "--version"),
                        "npm": version_of("npm", "--version"),
                        "python": version_of("python", "--version")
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
                            "languages": analysis.data.languages
                        }),
                    },
                    Err(error) => error_value("analysis_failed", &error.to_string()),
                }
            }
            _ => error_value("unknown_tool", &format!("unknown tool `{name}`")),
        }
    }
}

fn error_value(code: &str, message: &str) -> serde_json::Value {
    serde_json::json!({"ok":false,"status":"failed","code":code,"error":message})
}

fn approval_cache_root() -> std::io::Result<PathBuf> {
    let root = std::env::temp_dir()
        .join(".universal-cache")
        .join("approvals-v1");
    std::fs::create_dir_all(&root)?;
    Ok(root)
}

fn valid_persisted_job_id(job_id: &str) -> bool {
    !job_id.is_empty()
        && job_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn create_approval_challenge(
    action: &str,
    exact_target: &str,
) -> Result<serde_json::Value, String> {
    const MAX_APPROVAL_CHALLENGES: usize = 256;
    let root = approval_cache_root().map_err(|error| error.to_string())?;
    let entries = std::fs::read_dir(&root)
        .map(|read| read.count())
        .unwrap_or(MAX_APPROVAL_CHALLENGES);
    if entries >= MAX_APPROVAL_CHALLENGES {
        return Err("approval challenge capacity is exhausted".to_string());
    }
    let nonce = format!(
        "{}\0{}\0{}\0{}\0",
        unix_time_ms().unwrap_or(0),
        std::process::id(),
        action,
        exact_target
    );
    let challenge_id = sha256_hex(nonce.as_bytes());
    let phrase = format!("UNIVERSAL-APPROVE-{challenge_id}");
    let token = sha256_hex(format!("{challenge_id}\0{phrase}").as_bytes());
    let challenge = serde_json::json!({
        "schema_version": 1,
        "challenge_id": challenge_id,
        "action": action,
        "exact_target": exact_target,
        "required_phrase": phrase,
        "approval_token": token,
        "used": false,
        "created_at_unix_ms": unix_time_ms().unwrap_or(0)
    });
    let path = root.join(format!("{challenge_id}.json"));
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&challenge).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    Ok(challenge)
}

fn consume_approval_challenge(
    challenge_id: &str,
    approval_token: &str,
) -> Result<serde_json::Value, String> {
    if !valid_plan_id(challenge_id) {
        return Err("challenge_id must be 64 lowercase hexadecimal characters".to_string());
    }
    let root = approval_cache_root().map_err(|error| error.to_string())?;
    let canonical_root = root
        .canonicalize()
        .map_err(|error| format!("approval cache is unavailable: {error}"))?;
    let path = root.join(format!("{challenge_id}.json"));
    let canonical_path = path
        .canonicalize()
        .map_err(|error| format!("approval challenge is unavailable: {error}"))?;
    if !canonical_path.starts_with(&canonical_root) {
        return Err("approval challenge resolves outside the approval cache".to_string());
    }
    let mut challenge: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&canonical_path).map_err(|error| error.to_string())?)
            .map_err(|error| format!("approval challenge is malformed: {error}"))?;
    if challenge.get("used").and_then(|value| value.as_bool()) == Some(true) {
        return Err("approval challenge has already been consumed".to_string());
    }
    if challenge
        .get("approval_token")
        .and_then(|value| value.as_str())
        != Some(approval_token)
    {
        return Err("approval token is invalid".to_string());
    }
    challenge["used"] = serde_json::json!(true);
    std::fs::write(
        &canonical_path,
        serde_json::to_vec_pretty(&challenge).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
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
    let root = approval_cache_root().map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    let path = root.join(format!("{challenge_id}.json"));
    let mut challenge: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).map_err(|error| {
            (
                EXIT_FAILED_PREFLIGHT,
                format!("challenge unavailable: {error}"),
            )
        })?)
        .map_err(|error| {
            (
                EXIT_FAILED_PREFLIGHT,
                format!("challenge malformed: {error}"),
            )
        })?;
    if challenge.get("used").and_then(|value| value.as_bool()) == Some(true) {
        return Err((
            EXIT_OUTPUT_CONFLICT,
            "challenge already consumed".to_string(),
        ));
    }
    let required_phrase = challenge
        .get("required_phrase")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if confirmation != Some(required_phrase) {
        return Err((
            EXIT_INVALID_ARGUMENT,
            format!("--confirm {required_phrase} is required"),
        ));
    }
    let token = challenge
        .get("approval_token")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();
    challenge["used"] = serde_json::json!(true);
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&challenge)
            .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?,
    )
    .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
    let result = serde_json::json!({
        "ok": true,
        "status": "approved",
        "schema_version": 1,
        "challenge_id": challenge_id,
        "approval_token": token,
        "action": challenge["action"],
        "exact_target": challenge["exact_target"]
    });
    if json_output {
        print_json(&result);
    } else {
        println!("Approval granted for {}.", challenge["exact_target"]);
        println!("approval_token={token}");
    }
    Ok(())
}

fn read_cached_plan(plan_id: &str) -> Result<serde_json::Value, String> {
    if !valid_plan_id(plan_id) {
        return Err("plan_id must be 64 lowercase hexadecimal characters".to_string());
    }

    let cache_root = std::env::temp_dir().join(".universal-cache").join("v1");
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
            "description":"Return language hints and evidence under the MCP startup directory.",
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
            "description":"Retrieve a bounded cached plan by its deterministic plan ID.",
            "inputSchema":{"type":"object","properties":{"plan_id":{"type":"string","pattern":"^[a-f0-9]{64}$"}},"required":["plan_id"],"additionalProperties":false}
        },
        {
            "name":"universal_get_ir_summary",
            "description":"Create a supported read-only plan and return its bounded IR and compatibility summary.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"},"toml":{"type":"string","maxLength":1048576}},"required":["toml"],"additionalProperties":false}
        },
        {
            "name":"universal_start_conversion",
            "description":"Start a bounded background job for a supported TypeScript DTO conversion into a new directory under the MCP startup root.",
            "inputSchema":{"type":"object","properties":{"source":{"type":"string"},"output":{"type":"string"},"toml":{"type":"string","maxLength":1048576}},"required":["output","toml"],"additionalProperties":false}
        },
        {
            "name":"universal_list_jobs",
            "description":"List bounded in-process conversion job metadata.",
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
            "description":"Create a separate human approval challenge for destructive operations; the tool never approves it itself.",
            "inputSchema":{"type":"object","properties":{"action":{"type":"string"},"exact_target":{"type":"string","maxLength":4096},"challenge_id":{"type":"string","pattern":"^[a-f0-9]{64}$"},"approval_token":{"type":"string","pattern":"^[a-f0-9]{64}$"}},"additionalProperties":false}
        },
        {
            "name":"universal_retry_job",
            "description":"Retry only a completed failed new-output conversion job.",
            "inputSchema":{"type":"object","properties":{"job_id":{"type":"string"}},"required":["job_id"],"additionalProperties":false}
        },
        {
            "name":"universal_restore_backup",
            "description":"Restore a backup only after consuming a separate human approval challenge.",
            "inputSchema":{"type":"object","properties":{"backup_id":{"type":"string"},"destination":{"type":"string"},"challenge_id":{"type":"string","pattern":"^[a-f0-9]{64}$"},"approval_token":{"type":"string","pattern":"^[a-f0-9]{64}$"}},"required":["backup_id","destination","challenge_id","approval_token"],"additionalProperties":false}
        },
        {
            "name":"universal_list_dependency_actions",
            "description":"Return planned dependency actions without installing or changing dependencies.",
            "inputSchema":{"type":"object","properties":{"path":{"type":"string"},"toml":{"type":"string","maxLength":1048576}},"required":["toml"],"additionalProperties":false}
        },
        {
            "name":"universal_install_toolchain",
            "description":"Fail closed; toolchain installation is not implemented.",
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
        "universal://capabilities" => Some((
            "application/json",
            serde_json::json!({
                "schema_version": 1,
                "project_analysis": true,
                "structured_spec_validation": true,
                "semantic_source_conversion": false,
                "locked_dependency_sbom": true,
                "scaffold_targets": ["react-typescript","python-fastapi"],
                "partial_structural_conversion_pairs": [
                    "typescript-interfaces->python-pydantic",
                    "typescript-interfaces->rust-struct"
                ],
                "mcp_write_operations": server.allow_new_output,
                "mcp_jobs": true,
                "mcp_job_progress_notifications": false,
                "mcp_external_approval": false
            })
            .to_string(),
        )),
        "universal://languages" => Some((
            "application/json",
            serde_json::json!({
                "schema_version": 1,
                "languages": [
                    {"id":"typescript","extensions":[".ts",".tsx"],"syntax_parser":true,"semantic_frontend":false},
                    {"id":"javascript","extensions":[".js",".jsx",".mjs",".cjs"],"syntax_parser":false,"semantic_frontend":false},
                    {"id":"rust","extensions":[".rs"],"syntax_parser":false,"semantic_frontend":false},
                    {"id":"python","extensions":[".py"],"syntax_parser":false,"semantic_frontend":false},
                    {"id":"swift","extensions":[".swift"],"syntax_parser":false,"semantic_frontend":false},
                    {"id":"java-kotlin","extensions":[".java",".kt"],"syntax_parser":false,"semantic_frontend":false},
                    {"id":"csharp","extensions":[".cs"],"syntax_parser":false,"semantic_frontend":false},
                    {"id":"go","extensions":[".go"],"syntax_parser":false,"semantic_frontend":false},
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
                "partial_structural_conversion_pairs": [
                    {"source":"typescript-interfaces","target":"python-pydantic","status":"partial"},
                    {"source":"typescript-interfaces","target":"rust-struct","status":"partial"}
                ]
            })
            .to_string(),
        )),
        "universal://compatibility-matrix" => Some((
            "application/json",
            serde_json::json!({
                "schema_version": 1,
                "pairs": [
                    {"source":"typescript-interfaces","target":"python-pydantic","status":"partial"},
                    {"source":"typescript-interfaces","target":"rust-struct","status":"partial"}
                ],
                "all_other_pairs": "unsupported"
            })
            .to_string(),
        )),
        "universal://plugins" => Some((
            "application/json",
            serde_json::json!({
                "schema_version": 1,
                "plugins": UniversalApplication.list_plugins()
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

const MAX_MCP_MESSAGE_BYTES: usize = 1024 * 1024;

async fn read_bounded_mcp_line<R>(input: &mut R) -> Result<Option<(Vec<u8>, bool)>, std::io::Error>
where
    R: AsyncBufRead + Unpin,
{
    let mut line = Vec::new();
    let mut too_long = false;
    loop {
        let available = input.fill_buf().await?;
        if available.is_empty() {
            return if line.is_empty() && !too_long {
                Ok(None)
            } else {
                Ok(Some((line, too_long)))
            };
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(available.len(), |index| index + 1);
        let content_length = newline.unwrap_or(consumed);
        if !too_long {
            let remaining = MAX_MCP_MESSAGE_BYTES.saturating_sub(line.len());
            if content_length > remaining {
                line.extend_from_slice(&available[..remaining]);
                too_long = true;
            } else {
                line.extend_from_slice(&available[..content_length]);
            }
        }
        input.consume(consumed);
        if newline.is_some() {
            return Ok(Some((line, too_long)));
        }
    }
}

async fn run_mcp(allow_new_output: bool) -> Result<(), (i32, String)> {
    let root = std::env::current_dir()
        .and_then(|path| path.canonicalize())
        .map_err(|error| (EXIT_FAILED_PREFLIGHT, error.to_string()))?;
    let server = McpServer::new(root, allow_new_output);
    let mut input = BufReader::new(tokio::io::stdin());
    let mut output = tokio::io::stdout();
    let mut lifecycle = McpLifecycle::AwaitingInitialize;
    while let Some((line, too_long)) = read_bounded_mcp_line(&mut input)
        .await
        .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?
    {
        if too_long {
            send_mcp_response(
                &mut output,
                serde_json::json!({
                    "jsonrpc":"2.0",
                    "id":null,
                    "error":{"code":-32700,"message":"request exceeds the 1 MiB message limit"}
                }),
            )
            .await?;
            continue;
        }
        let request: serde_json::Value = match serde_json::from_slice(&line) {
            Ok(request) => request,
            Err(error) => {
                send_mcp_response(
                    &mut output,
                    serde_json::json!({
                        "jsonrpc":"2.0",
                        "id":null,
                        "error":{"code":-32700,"message":error.to_string()}
                    }),
                )
                .await?;
                continue;
            }
        };
        if !request.is_object() {
            send_mcp_response(
                &mut output,
                serde_json::json!({
                    "jsonrpc":"2.0",
                    "id":null,
                    "error":{"code":-32600,"message":"invalid request"}
                }),
            )
            .await?;
            continue;
        }
        let id = request.get("id").cloned();
        let method = request.get("method").and_then(|value| value.as_str());
        if request.get("jsonrpc").and_then(|value| value.as_str()) != Some("2.0")
            || method.is_none()
            || id
                .as_ref()
                .is_some_and(|value| !(value.is_string() || value.is_number()))
        {
            let response_id = if id
                .as_ref()
                .is_some_and(|value| !(value.is_string() || value.is_number()))
            {
                serde_json::Value::Null
            } else {
                id.unwrap_or(serde_json::Value::Null)
            };
            send_mcp_response(
                &mut output,
                serde_json::json!({
                    "jsonrpc":"2.0",
                    "id":response_id,
                    "error":{"code":-32600,"message":"invalid request"}
                }),
            )
            .await?;
            continue;
        }
        if request
            .get("params")
            .is_some_and(|params| !params.is_object())
        {
            if let Some(id) = id.clone() {
                send_mcp_response(
                    &mut output,
                    serde_json::json!({
                        "jsonrpc":"2.0",
                        "id":id,
                        "error":{"code":-32602,"message":"invalid params"}
                    }),
                )
                .await?;
            }
            continue;
        }
        let method = method.unwrap_or("");
        if method == "notifications/initialized" {
            if lifecycle == McpLifecycle::AwaitingInitializedNotification {
                lifecycle = McpLifecycle::Ready;
            }
            continue;
        }
        let Some(id) = id else {
            continue;
        };
        let params = request.get("params").unwrap_or(&serde_json::Value::Null);
        if method == "initialize" {
            if lifecycle != McpLifecycle::AwaitingInitialize {
                send_mcp_response(
                    &mut output,
                    serde_json::json!({
                        "jsonrpc":"2.0",
                        "id":id,
                        "error":{"code":-32600,"message":"server is already initialized"}
                    }),
                )
                .await?;
                continue;
            }
            let client_info = params.get("clientInfo");
            if params
                .get("protocolVersion")
                .and_then(|value| value.as_str())
                .is_none()
                || !params
                    .get("capabilities")
                    .is_some_and(serde_json::Value::is_object)
                || !client_info.is_some_and(|client| {
                    client
                        .get("name")
                        .and_then(|value| value.as_str())
                        .is_some()
                        && client
                            .get("version")
                            .and_then(|value| value.as_str())
                            .is_some()
                })
            {
                send_mcp_response(
                    &mut output,
                    serde_json::json!({
                        "jsonrpc":"2.0",
                        "id":id,
                        "error":{"code":-32602,"message":"initialize requires protocolVersion, capabilities, and clientInfo name/version"}
                    }),
                )
                .await?;
                continue;
            }
        } else if lifecycle != McpLifecycle::Ready {
            send_mcp_response(
                &mut output,
                serde_json::json!({
                    "jsonrpc":"2.0",
                    "id":id,
                    "error":{"code":-32002,"message":"server initialization handshake is incomplete"}
                }),
            )
            .await?;
            continue;
        }
        let response = match method {
            "initialize" => {
                lifecycle = McpLifecycle::AwaitingInitializedNotification;
                serde_json::json!({
                    "jsonrpc":"2.0",
                    "id":id,
                    "result":{
                        "protocolVersion":MCP_PROTOCOL_VERSION,
                        "capabilities":{
                            "tools":{"listChanged":false},
                            "resources":{"listChanged":false},
                            "prompts":{"listChanged":false}
                        },
                        "serverInfo":{"name":"universal","version":env!("CARGO_PKG_VERSION")},
                        "instructions": if server.allow_new_output {
                            "Read-only project analysis and explicitly enabled new-directory DTO conversion jobs are limited to the MCP startup directory."
                        } else {
                            "Read-only project analysis and scaffold-spec services are limited to the MCP startup directory; new-output conversion is disabled."
                        }
                    }
                })
            }
            "tools/list" => serde_json::json!({
                "jsonrpc":"2.0","id":id,"result":{"tools":mcp_tools()}
            }),
            "resources/list" => serde_json::json!({
                "jsonrpc":"2.0",
                "id":id,
                "result":{"resources":[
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
                ]}
            }),
            "resources/templates/list" => serde_json::json!({
                "jsonrpc":"2.0",
                "id":id,
                "result":{"resourceTemplates":[
                    {"uriTemplate":"universal://jobs/{job_id}","name":"UNIVERSAL job status","mimeType":"application/json","description":"Read-only metadata for a job retained by this MCP server process."}
                ]}
            }),
            "resources/read" => {
                let uri = params
                    .get("uri")
                    .and_then(|value| value.as_str())
                    .unwrap_or("");
                match read_mcp_resource(&server, uri) {
                    Some((mime, text)) => serde_json::json!({
                        "jsonrpc":"2.0",
                        "id":id,
                        "result":{"contents":[{"uri":uri,"mimeType":mime,"text":text}]}
                    }),
                    None => serde_json::json!({
                        "jsonrpc":"2.0",
                        "id":id,
                        "error":{"code":-32002,"message":"resource not found"}
                    }),
                }
            }
            "prompts/list" => serde_json::json!({
                "jsonrpc":"2.0",
                "id":id,
                "result":{"prompts":[
                    {"name":"universal_migrate_existing_project","description":"Inspect an existing project and plan only a documented supported operation."},
                    {"name":"universal_create_project_from_spec","description":"Validate a versioned specification and create only a supported deterministic scaffold."},
                    {"name":"universal_compare_conversion_targets","description":"Compare the two partial DTO targets without claiming semantic translation."},
                    {"name":"universal_review_conversion_report","description":"Review diagnostics, provenance, and actual validation statuses."},
                    {"name":"universal_recover_failed_conversion","description":"Inspect backups and explain the local confirmation-gated recovery flow."},
                    {"name":"universal_scaffold","description":"Plan a deterministic scaffold without claiming source translation."},
                    {"name":"universal_analyze","description":"Inspect a project and report evidence honestly."},
                    {"name":"universal_report_review","description":"Review manifest, diagnostics, and provenance outputs."},
                    {"name":"universal_recovery","description":"Review backup inventory and explain safe local restoration."}
                ]}
            }),
            "prompts/get" => {
                let name = params
                    .get("name")
                    .and_then(|value| value.as_str())
                    .unwrap_or("");
                let prompt = match name {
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
                };
                match prompt {
                    Some((description, prompt)) => serde_json::json!({
                        "jsonrpc":"2.0",
                        "id":id,
                        "result":{
                            "description":description,
                            "messages":[{"role":"user","content":{"type":"text","text":prompt}}]
                        }
                    }),
                    None => serde_json::json!({
                        "jsonrpc":"2.0",
                        "id":id,
                        "error":{"code":-32602,"message":"unknown prompt"}
                    }),
                }
            }
            "tools/call" => {
                let name = params.get("name").and_then(|value| value.as_str());
                let arguments = params.get("arguments").unwrap_or(&serde_json::Value::Null);
                let result = name
                    .map(|name| server.call_tool(name, arguments))
                    .unwrap_or_else(|| error_value("invalid_arguments", "tool name is required"));
                let is_error = result.get("ok").and_then(|value| value.as_bool()) == Some(false);
                let text = serde_json::to_string_pretty(&result)
                    .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
                serde_json::json!({
                    "jsonrpc":"2.0",
                    "id":id,
                    "result":{
                        "content":[{"type":"text","text":text}],
                        "structuredContent":result,
                        "isError":is_error
                    }
                })
            }
            _ => serde_json::json!({
                "jsonrpc":"2.0",
                "id":id,
                "error":{"code":-32601,"message":format!("method not found: {method}")}
            }),
        };
        send_mcp_response(&mut output, response).await?;
    }
    server.cancel_active_jobs();
    while server.active_jobs.load(Ordering::Acquire) > 0 {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    Ok(())
}

async fn send_mcp_response(
    output: &mut tokio::io::Stdout,
    response: serde_json::Value,
) -> Result<(), (i32, String)> {
    let mut line =
        serde_json::to_vec(&response).map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
    line.push(b'\n');
    output
        .write_all(&line)
        .await
        .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))?;
    output
        .flush()
        .await
        .map_err(|error| (EXIT_INTERNAL_ERROR, error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_root() -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            ".universal-cli-test-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        root.canonicalize().unwrap()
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
                &serde_json::json!({"plan_id":plan_id}),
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
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mcp_plugin_info_returns_registered_plugin_metadata() {
        let server = McpServer::new(PathBuf::from("."), false);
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
    }

    #[test]
    fn mcp_restore_requires_and_validates_a_human_approval_challenge() {
        let root = temporary_root();
        let server = McpServer::new(root.clone(), false);
        let missing = server.call_tool(
            "universal_restore_backup",
            &serde_json::json!({
                "backup_id":"backup",
                "destination":"destination"
            }),
        );
        assert_eq!(missing["code"], "approval_required");

        let challenge = server.call_tool(
            "universal_approve_plan",
            &serde_json::json!({
                "action":"restore-backup",
                "exact_target":root.join("backup").to_string_lossy()
            }),
        );
        assert_eq!(challenge["ok"], true);
        assert_eq!(challenge["requires_approval"], true);
        let challenge_id = challenge["approval_challenge"]["challenge_id"]
            .as_str()
            .unwrap();
        let token = challenge["approval_challenge"]["approval_token"]
            .as_str()
            .unwrap();
        let consumed = server.call_tool(
            "universal_approve_plan",
            &serde_json::json!({
                "challenge_id":challenge_id,
                "approval_token":token
            }),
        );
        assert_eq!(consumed["ok"], true);
        assert_eq!(consumed["status"], "approved");

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn active_job_guard_fails_unfinished_job_and_releases_capacity() {
        let job_id = "job-interrupted".to_string();
        let job = McpJob {
            id: job_id.clone(),
            plan_id: None,
            spec_toml: String::new(),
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
        };
        let registry = Arc::new(Mutex::new(BTreeMap::from([(job_id.clone(), job)])));
        let active_jobs = Arc::new(AtomicUsize::new(1));
        let job_resource = read_mcp_resource(
            &McpServer {
                allowed_root: PathBuf::from("."),
                jobs: registry.clone(),
                active_jobs: active_jobs.clone(),
                allow_new_output: false,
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
        });

        let jobs = registry.lock().unwrap();
        let job = jobs.get(&job_id).unwrap();
        assert_eq!(job.status, "failed");
        assert_eq!(job.phase, "complete");
        assert_eq!(job.error.as_ref().unwrap()["code"], "job_worker_terminated");
        assert_eq!(active_jobs.load(Ordering::Acquire), 0);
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
                    plan_id: None,
                    spec_toml: String::new(),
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
        std::fs::remove_dir_all(root).unwrap();
    }
}
