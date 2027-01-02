//! Shared frontend registry and multi-frontend compilation (plan sections 6 and 7).
//!
//! The registry selects built-in frontends by stable language ID and records
//! honest capability metadata. A registry entry is not a support claim: status
//! comes from the documented status vocabulary and is never promoted without
//! behavior evidence. `run_frontends` executes the selected language groups with
//! bounded concurrency and deterministic ordering, validating that every
//! returned span belongs to a file the frontend was given. `assemble_project_ir`
//! composes the resulting language units into a validated `ProjectIr` without
//! flattening language or component boundaries.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use universal_core::{
    ConfigReference, DependencyEdge, Diagnostic, ExternalContract, FeatureEvidence,
    ProjectDependencyGraph, ProjectIr, ProjectIrComponent, ProjectIrMetadata, ProjectModule,
    ProjectResource, ProjectSourceMap, ProjectSourceMapEntry, ProjectSymbol, SemanticIr,
    SemanticIrUnit, Severity, SymbolIndex, FEATURE_STATUSES, PROJECT_IR_GENERATOR,
    PROJECT_IR_SCHEMA_VERSION, PROJECT_IR_VERSION,
};

use crate::{
    canonical_language_id, extract_c_semantic_ir, extract_cpp_semantic_ir,
    extract_csharp_semantic_ir, extract_dart_semantic_ir, extract_go_semantic_ir,
    extract_java_semantic_ir, extract_kotlin_semantic_ir, extract_objc_semantic_ir,
    extract_php_semantic_ir, extract_python_semantic_ir, extract_rust_semantic_ir,
    extract_scala_semantic_ir, extract_swift_semantic_ir, extract_typescript_semantic_ir,
    extract_vbnet_semantic_ir, extract_zig_semantic_ir, frontend_status, ProjectError,
    ProjectSourceInventory, SelectionResolution, SourceFileRecord,
};

/// Cap on concurrent frontend executions.
pub const MAX_CONCURRENT_FRONTENDS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FrontendStatus {
    Identified,
    Parsed,
    Semantic,
    Partial,
    Experimental,
    Verified,
    Unsupported,
    Blocked,
}

impl FrontendStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Identified => "IDENTIFIED",
            Self::Parsed => "PARSED",
            Self::Semantic => "SEMANTIC",
            Self::Partial => "PARTIAL",
            Self::Experimental => "EXPERIMENTAL",
            Self::Verified => "VERIFIED",
            Self::Unsupported => "UNSUPPORTED",
            Self::Blocked => "BLOCKED",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendDescriptor {
    pub language_id: &'static str,
    pub frontend_id: &'static str,
    pub display_name: &'static str,
    pub status: FrontendStatus,
    pub semantic_profile: &'static str,
    pub extensions: &'static [&'static str],
    pub parser_dependency: &'static str,
    pub parser_license: &'static str,
    pub native_ffi: bool,
    pub supports_module_resolution: bool,
    pub supports_incremental_parsing: bool,
    pub conformance_suite: &'static str,
    pub supported_features: &'static [&'static str],
    pub known_unsupported: &'static [&'static str],
}

/// The single data-driven catalog of built-in source frontends.
pub const FRONTEND_DESCRIPTORS: &[FrontendDescriptor] = &[
    FrontendDescriptor {
        language_id: "typescript",
        frontend_id: "builtin-typescript",
        display_name: "TypeScript / TSX semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "typescript-semantic-v1",
        extensions: &["ts", "tsx"],
        parser_dependency: "tree-sitter-typescript 0.23",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: true,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, ts_behavior, ts_async, ts_nullable",
        supported_features: &[
            "interfaces",
            "aliases",
            "enums",
            "classes",
            "generics",
            "typed functions",
            "control flow",
            "relative imports",
            "async",
            "exceptions",
        ],
        known_unsupported: &[
            "any",
            "decorators",
            "dynamic imports",
            "mixed data+method interfaces",
            "switch fallthrough",
        ],
    },
    FrontendDescriptor {
        language_id: "javascript",
        frontend_id: "builtin-javascript",
        display_name: "JavaScript (JSDoc-typed) frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "javascript-jsdoc-v1",
        extensions: &["js", "jsx", "mjs", "cjs"],
        parser_dependency: "tree-sitter-typescript 0.23 (JSDoc normalization)",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: true,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, js_frontend, ts_nullable",
        supported_features: &[
            "JSDoc-typed functions",
            "simple arrows",
            "nullable JSDoc types",
        ],
        known_unsupported: &[
            "untyped JavaScript",
            "CommonJS require",
            "@typedef",
            "dynamic values",
        ],
    },
    FrontendDescriptor {
        language_id: "python",
        frontend_id: "builtin-python",
        display_name: "Python semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "python-semantic-v1",
        extensions: &["py"],
        parser_dependency: "tree-sitter-python 0.25",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: true,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, behavior, python_multipackage",
        supported_features: &[
            "modules",
            "relative imports",
            "typed functions",
            "classes",
            "dataclasses",
            "enums",
            "Protocol",
            "TypeVar/Generic",
            "control flow",
            "literal match",
        ],
        known_unsupported: &[
            "dynamic imports",
            "decorators beyond dataclass",
            "defaults",
            "*args/**kwargs",
            "comprehensions",
            "generators",
            "untyped parameters",
        ],
    },
    FrontendDescriptor {
        language_id: "go",
        frontend_id: "builtin-go",
        display_name: "Go semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "go-semantic-v1",
        extensions: &["go"],
        parser_dependency: "tree-sitter-go 0.25",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: false,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, go_frontend, go_backend",
        supported_features: &[
            "typed functions",
            "structs",
            "pointer receivers",
            "switch",
            "exceptions via panic",
        ],
        known_unsupported: &[
            "generics",
            "interfaces",
            "maps",
            "multi-value returns",
            "multiple packages",
            "imports",
            "integer division/modulo",
        ],
    },
    FrontendDescriptor {
        language_id: "java",
        frontend_id: "builtin-java",
        display_name: "Java semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "java-semantic-v1",
        extensions: &["java"],
        parser_dependency: "tree-sitter-java 0.23",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: false,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, java_frontend",
        supported_features: &[
            "classes",
            "enums",
            "fields",
            "constructors",
            "methods",
            "static methods",
            "control flow",
            "primitives and String",
        ],
        known_unsupported: &[
            "packages",
            "imports",
            "generics",
            "inheritance",
            "interfaces",
            "lambdas",
            "arrays",
            "null",
            "exceptions",
            "overloads",
        ],
    },
    FrontendDescriptor {
        language_id: "rust",
        frontend_id: "builtin-rust",
        display_name: "Rust semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "rust-semantic-v1",
        extensions: &["rs"],
        parser_dependency: "tree-sitter-rust 0.24",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: false,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, rust_frontend",
        supported_features: &[
            "named-field structs",
            "unit enums",
            "type aliases",
            "typed free functions",
            "&str parameters",
            "Vec<T> and Option<T>",
            "control flow",
            "struct literals",
        ],
        known_unsupported: &[
            "macros",
            "generics",
            "traits and impl blocks",
            "lifetimes and references beyond &str parameters",
            "closures",
            "async and unsafe",
            "attributes (including #[derive])",
            "match",
            "indexing and slicing",
            "casts",
            "const/static items",
            "modules and imports",
        ],
    },
    FrontendDescriptor {
        language_id: "c",
        frontend_id: "builtin-c",
        display_name: "C semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "c-semantic-v1",
        extensions: &["c"],
        parser_dependency: "tree-sitter-c 0.24",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: false,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, c_frontend",
        supported_features: &[
            "typed free functions",
            "const char * strings",
            "file-scope const variables",
            "control flow",
            "calls between defined functions",
        ],
        known_unsupported: &[
            "pointers (except const char *)",
            "arrays, structs, unions and enums",
            "typedefs and named types",
            "plain char",
            "casts and sizeof",
            "switch, goto and do-while",
            "macros and preprocessor directives beyond #include",
            "mutable globals",
            "integer division",
            "string comparison",
        ],
    },
    FrontendDescriptor {
        language_id: "cpp",
        frontend_id: "builtin-cpp",
        display_name: "C++ semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "cpp-semantic-v1",
        extensions: &["cpp", "cc", "cxx"],
        parser_dependency: "tree-sitter-cpp 0.23",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: false,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, cpp_frontend",
        supported_features: &[
            "typed free functions",
            "std::string by value and const&",
            "string concatenation",
            "file-scope const variables",
            "control flow",
            "calls between defined functions",
        ],
        known_unsupported: &[
            "classes, namespaces and templates",
            "pointers (except const char *)",
            "non-const references",
            "arrays, structs, unions and enums",
            "typedefs and named types other than std::string",
            "plain char",
            "casts and sizeof",
            "switch, goto and do-while",
            "macros and preprocessor directives beyond #include",
            "mutable globals",
            "integer division",
            "string comparison",
        ],
    },
    FrontendDescriptor {
        language_id: "csharp",
        frontend_id: "builtin-csharp",
        display_name: "C# semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "csharp-semantic-v1",
        extensions: &["cs"],
        parser_dependency: "tree-sitter-c-sharp 0.25",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: false,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, csharp_frontend",
        supported_features: &[
            "static classes and methods",
            "const fields",
            "primitives and string",
            "control flow",
            "arrow-bodied methods",
            "calls between defined static methods",
        ],
        known_unsupported: &[
            "namespaces, structs, records and interfaces",
            "instance fields, methods, constructors and properties",
            "generics and overloads",
            "ref/out/in/params parameters",
            "arrays and collections",
            "float and char and object",
            "casts",
            "switch and goto",
            "integer division",
            "string comparison",
        ],
    },
    FrontendDescriptor {
        language_id: "kotlin",
        frontend_id: "builtin-kotlin",
        display_name: "Kotlin semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "kotlin-semantic-v1",
        extensions: &["kt", "kts"],
        parser_dependency: "tree-sitter-kotlin-ng 1.1",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: false,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, kotlin_frontend",
        supported_features: &[
            "top-level functions",
            "const val constants",
            "primitives, String and nullable types",
            "control flow",
            "integer range loops",
            "expression-bodied functions with explicit return types",
            "calls between defined functions",
        ],
        known_unsupported: &[
            "packages and imports",
            "classes, objects, interfaces and enums",
            "generics and extension functions",
            "lambdas and function types",
            "arrays and collections",
            "Float, Char and Any",
            "casts and smart casts",
            "when expressions and labels",
            "string templates",
            "integer division",
            "string comparison",
            "null literals",
            "named, spread and vararg arguments and default values",
            "continue inside a range-for",
        ],
    },
    FrontendDescriptor {
        language_id: "dart",
        frontend_id: "builtin-dart",
        display_name: "Dart semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "dart-semantic-v1",
        extensions: &["dart"],
        parser_dependency: "tree-sitter-dart 0.3",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: false,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, dart_frontend",
        supported_features: &[
            "top-level functions",
            "const constants",
            "primitives, String and nullable types",
            "control flow",
            "arrow-bodied functions",
            "conditional expressions",
            "calls between defined functions",
        ],
        known_unsupported: &[
            "libraries and imports",
            "classes, extensions and mixins",
            "generics",
            "lambdas and closures",
            "cascades and collections",
            "num, dynamic and Object",
            "casts and type tests",
            "switch expressions and statements",
            "string interpolation",
            "integer division",
            "string comparison",
            "null literals",
            "named, optional and default arguments",
            "continue inside a for with an update",
        ],
    },
    FrontendDescriptor {
        language_id: "swift",
        frontend_id: "builtin-swift",
        display_name: "Swift semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "swift-semantic-v1",
        extensions: &["swift"],
        parser_dependency: "tree-sitter-swift 0.7",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: false,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, swift_frontend",
        supported_features: &[
            "top-level functions",
            "let constants",
            "primitives, String and optional types",
            "control flow",
            "integer range loops",
            "conditional expressions",
            "calls between defined functions",
        ],
        known_unsupported: &[
            "imports and types (classes, structs, enums, protocols)",
            "generics",
            "closures",
            "Float, Character and Any",
            "optional binding and unwrapping",
            "guard, switch and do statements",
            "string interpolation",
            "integer division",
            "string comparison",
            "nil literals",
            "labeled arguments and default values",
            "continue inside a range-for",
        ],
    },
    FrontendDescriptor {
        language_id: "scala",
        frontend_id: "builtin-scala",
        display_name: "Scala semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "scala-semantic-v1",
        extensions: &["scala", "sc"],
        parser_dependency: "tree-sitter-scala 0.26",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: false,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, scala_frontend",
        supported_features: &[
            "single-object top-level functions",
            "val constants",
            "primitives and String",
            "control flow",
            "integer range loops",
            "block tail expressions",
            "calls between defined functions",
        ],
        known_unsupported: &[
            "packages and imports",
            "classes, traits and multiple objects",
            "generics and currying",
            "lambdas",
            "collections",
            "Float, Char and Any",
            "pattern matching",
            "string interpolation",
            "integer division",
            "string comparison",
            "null literals",
            "named, default and vararg arguments",
            "inferred return types",
        ],
    },
    FrontendDescriptor {
        language_id: "zig",
        frontend_id: "builtin-zig",
        display_name: "Zig semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "zig-semantic-v1",
        extensions: &["zig"],
        parser_dependency: "tree-sitter-zig 2.0",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: false,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, zig_frontend",
        supported_features: &[
            "top-level functions",
            "const constants",
            "primitives, bool and []const u8 strings",
            "control flow",
            "integer range loops",
            "@rem remainder",
            "calls between defined functions",
        ],
        known_unsupported: &[
            "structs, enums and unions",
            "comptime and error-valued functions",
            "pointers and arrays",
            "defer/errdefer and try",
            "other @builtins (including @mod)",
            "labeled blocks and loops",
            "integer division",
            "string comparison",
            "null/undefined literals",
            "continue inside a range-for",
        ],
    },
    FrontendDescriptor {
        language_id: "php",
        frontend_id: "builtin-php",
        display_name: "PHP semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "php-semantic-v1",
        extensions: &["php"],
        parser_dependency: "tree-sitter-php 0.26 (pure-PHP grammar)",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: false,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, php_frontend",
        supported_features: &[
            "typed top-level functions",
            "const constants",
            "primitives and string",
            "inferred locals declared by first assignment",
            "control flow",
            "ternary expressions",
            "calls between defined functions",
        ],
        known_unsupported: &[
            "classes, interfaces, traits and namespaces",
            "closures and arrow functions",
            "arrays and objects",
            "references, variadics and default values",
            "string interpolation and heredocs",
            "echo/print and other output constructs",
            "integer division (PHP / yields float)",
            "float %",
            "string comparison and loose equality on strings",
            "null literals and nullable types",
            "calls to undefined functions",
        ],
    },
    FrontendDescriptor {
        language_id: "vbnet",
        frontend_id: "builtin-vbnet",
        display_name: "VB.NET semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "vbnet-semantic-v1",
        extensions: &["vb"],
        parser_dependency: "tree-sitter-vbnet 1.1",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: false,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, vbnet_frontend",
        supported_features: &[
            "single-Module Function procedures",
            "Const fields",
            "primitives and String",
            "control flow",
            "inclusive For loops",
            "If(...) ternary form",
            "Mod remainder",
            "calls between defined functions",
        ],
        known_unsupported: &[
            "classes, namespaces and properties",
            "Sub procedures in the subset",
            "generics and lambdas",
            "arrays and collections",
            "Single, Decimal, Char, Object and Date",
            "Select Case and Try",
            "string interpolation",
            "non-short-circuit And/Or/Xor",
            "integer division (\\ operator)",
            "string comparison",
            "Nothing literals",
            "calls to undefined functions",
        ],
    },
    FrontendDescriptor {
        language_id: "objective-c",
        frontend_id: "builtin-objective-c",
        display_name: "Objective-C semantic frontend",
        status: FrontendStatus::Partial,
        semantic_profile: "objective-c-semantic-v1",
        extensions: &["m", "mm"],
        parser_dependency: "tree-sitter-objc 3.0",
        parser_license: "MIT",
        native_ffi: true,
        supports_module_resolution: false,
        supports_incremental_parsing: true,
        conformance_suite: "frontend_properties, objc_frontend",
        supported_features: &[
            "file-scope functions",
            "static const constants",
            "primitives, BOOL and NSString strings",
            "control flow",
            "ternary expressions",
            "calls between defined functions",
        ],
        known_unsupported: &[
            "classes, interfaces, protocols and implementations",
            "message sends ([obj msg])",
            "properties and blocks",
            "collection and number literals (@[], @{}, @(...))",
            "generics and lightweight generics",
            "float and plain char",
            "pointers other than string pointers",
            "casts and fixed arrays",
            "preprocessor directives",
            "integer division",
            "string comparison",
            "nil/NULL literals",
            "calls to undefined functions",
        ],
    },
];

pub fn frontend_descriptors() -> Vec<FrontendDescriptor> {
    FRONTEND_DESCRIPTORS.to_vec()
}

pub fn frontend_descriptor(language_id: &str) -> Option<&'static FrontendDescriptor> {
    FRONTEND_DESCRIPTORS
        .iter()
        .find(|descriptor| descriptor.language_id == language_id)
}

fn extract_for_language(
    language: &str,
    sources: &[(String, Vec<u8>)],
) -> Result<SemanticIr, ProjectError> {
    let result = match language {
        "typescript" => extract_typescript_semantic_ir(sources),
        "javascript" => extract_typescript_semantic_ir(sources),
        "python" => extract_python_semantic_ir(sources),
        "go" => extract_go_semantic_ir(sources),
        "java" => extract_java_semantic_ir(sources),
        "rust" => extract_rust_semantic_ir(sources),
        "c" => extract_c_semantic_ir(sources),
        "cpp" => extract_cpp_semantic_ir(sources),
        "csharp" => extract_csharp_semantic_ir(sources),
        "kotlin" => extract_kotlin_semantic_ir(sources),
        "dart" => extract_dart_semantic_ir(sources),
        "swift" => extract_swift_semantic_ir(sources),
        "scala" => extract_scala_semantic_ir(sources),
        "zig" => extract_zig_semantic_ir(sources),
        "php" => extract_php_semantic_ir(sources),
        "vbnet" => extract_vbnet_semantic_ir(sources),
        "objective-c" => extract_objc_semantic_ir(sources),
        other => {
            return Err(ProjectError::Unsupported(format!(
                "no semantic frontend registered for `{other}`"
            )))
        }
    };
    let mut ir = result.map_err(|error| ProjectError::Unsupported(error.to_string()))?;
    if language == "javascript" {
        // JSDoc JavaScript is lowered through the TypeScript frontend, whose
        // IR declares `typescript`. The registered unit language is
        // JavaScript; its `javascript-jsdoc-v1` profile records that spans
        // address the normalized text rather than the original `.js` bytes
        // (see `javascript_jsdoc` module documentation).
        ir.metadata.source_language = "javascript".to_string();
    }
    Ok(ir)
}

/// One frontend's validated output over an explicitly scoped set of files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendResult {
    pub language_id: String,
    pub frontend_id: String,
    pub frontend_version: String,
    pub semantic_profile: String,
    pub group_id: String,
    pub component_id: String,
    pub ir: SemanticIr,
    /// Sorted `(source_file_id, relative_path)` pairs consumed by this frontend.
    pub source_files: Vec<(String, String)>,
    pub diagnostics: Vec<Diagnostic>,
    pub feature_evidence: Vec<FeatureEvidence>,
}

fn feature_evidence(id: String, feature: &str, detail: String) -> FeatureEvidence {
    FeatureEvidence {
        id,
        feature: feature.to_string(),
        unit_id: None,
        source_file_id: None,
        status: "PARTIAL".to_string(),
        detail,
    }
}

fn check_span_containment(
    ir: &SemanticIr,
    allowed_paths: &BTreeSet<String>,
    language: &str,
) -> Result<(), String> {
    for entry in ir.source_map() {
        if !allowed_paths.contains(&entry.span.source_id) {
            return Err(format!(
                "{language} frontend returned a span for unassigned source `{}`",
                entry.span.source_id
            ));
        }
    }
    Ok(())
}

/// Run every selected supported language group in one request.
///
/// Results are ordered deterministically by group ID regardless of thread
/// completion order. Any failure fails the whole preflight; no partial result
/// is returned under the default fail-closed policy.
pub struct FrontendWork {
    group_id: String,
    language: String,
    component_id: String,
    frontend_id: String,
    files: Vec<(String, String)>,
}

pub fn run_frontends(
    inventory: &ProjectSourceInventory,
    selection: &SelectionResolution,
    cancel: &AtomicBool,
) -> Result<Vec<FrontendResult>, ProjectError> {
    let by_id: BTreeMap<&str, &SourceFileRecord> = inventory
        .files
        .iter()
        .map(|file| (file.id.as_str(), file))
        .collect();
    let mut work: Vec<FrontendWork> = Vec::new();
    for group_id in &selection.language_groups {
        if cancel.load(Ordering::Relaxed) {
            return Err(ProjectError::Unsupported(
                "frontend execution cancelled".into(),
            ));
        }
        let Some(group) = inventory.language_groups.iter().find(|g| &g.id == group_id) else {
            return Err(ProjectError::Unsupported(format!(
                "unknown language group `{group_id}`"
            )));
        };
        let Some(descriptor) = frontend_descriptor(&group.language) else {
            return Err(ProjectError::Unsupported(format!(
                "no semantic frontend for language `{}` (group `{group_id}`)",
                group.language
            )));
        };
        let mut files: Vec<(String, String)> = selection
            .selected_files
            .iter()
            .filter_map(|file_id| by_id.get(file_id.as_str()))
            .filter(|file| file.group_id.as_deref() == Some(group_id.as_str()))
            .map(|file| (file.id.clone(), file.relative_path.clone()))
            .collect();
        files.sort();
        if files.is_empty() {
            return Err(ProjectError::Unsupported(format!(
                "language group `{group_id}` has no selected source files"
            )));
        }
        let component_id = group.component_ids.first().cloned().ok_or_else(|| {
            ProjectError::Unsupported(format!("group `{group_id}` has no component"))
        })?;
        work.push(FrontendWork {
            group_id: group_id.clone(),
            language: group.language.clone(),
            component_id,
            frontend_id: descriptor.frontend_id.to_string(),
            files,
        });
    }

    let root = Path::new(&inventory.project_root.path);
    let results = std::thread::scope(|scope| {
        let results: Vec<_> = work
            .chunks(MAX_CONCURRENT_FRONTENDS)
            .flat_map(|chunk| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|work| {
                        let group_id = &work.group_id;
                        let language = &work.language;
                        let component_id = &work.component_id;
                        let frontend_id = &work.frontend_id;
                        let files = &work.files;
                        scope.spawn(move || -> Result<FrontendResult, String> {
                            if cancel.load(Ordering::Relaxed) {
                                return Err("frontend execution cancelled".to_string());
                            }
                            let mut sources = Vec::new();
                            let mut allowed_paths = BTreeSet::new();
                            for (_, relative) in files {
                                let absolute = root.join(relative);
                                let bytes = std::fs::read(&absolute).map_err(|error| {
                                    format!("failed to read {relative}: {error}")
                                })?;
                                sources.push((relative.clone(), bytes));
                                allowed_paths.insert(relative.clone());
                            }
                            let descriptor = frontend_descriptor(language)
                                .ok_or_else(|| format!("no semantic frontend for `{language}`"))?;
                            let ir = extract_for_language(language, &sources)
                                .map_err(|error| error.to_string())?;
                            check_span_containment(&ir, &allowed_paths, language)?;
                            if ir.modules.iter().all(|module| module.declarations.is_empty()) {
                                return Err(format!(
                                    "{language} frontend produced no declarations from the selected files"
                                ));
                            }
                            let mut diagnostics = Vec::new();
                            for d in &ir.validate().diagnostics {
                                diagnostics.push(Diagnostic {
                                    code: d.code.clone(),
                                    severity: Severity::Error,
                                    stage: "frontend".to_string(),
                                    message: d.message.clone(),
                                    remediation: d.span.as_ref().map(|span| {
                                        format!(
                                            "source `{}` at {}:{}",
                                            span.source_id, span.start_byte, span.end_byte
                                        )
                                    }),
                                });
                            }
                            let mut evidence = vec![feature_evidence(
                                format!("frontend:{group_id}"),
                                "semantic-frontend",
                                format!(
                                    "{} ({}), {} files, status {}",
                                    descriptor.display_name,
                                    descriptor.frontend_id,
                                    files.len(),
                                    descriptor.status.as_str()
                                ),
                            )];
                            evidence.push(feature_evidence(
                                format!("profile:{group_id}"),
                                "semantic-profile",
                                format!("{} / {}", language, descriptor.semantic_profile),
                            ));
                            Ok(FrontendResult {
                                language_id: language.clone(),
                                frontend_id: frontend_id.clone(),
                                frontend_version: env!("CARGO_PKG_VERSION").to_string(),
                                semantic_profile: descriptor.semantic_profile.to_string(),
                                group_id: group_id.clone(),
                                component_id: component_id.clone(),
                                ir,
                                source_files: files.clone(),
                                diagnostics,
                                feature_evidence: evidence,
                            })
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle
                            .join()
                            .unwrap_or_else(|_| Err("frontend panicked".into()))
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        results
    });
    results
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .map_err(ProjectError::Unsupported)
}

/// Assemble all frontend results into one validated `ProjectIr`.
///
/// Component and language boundaries are preserved; identical symbol names in
/// different components receive distinct component-scoped qualified names and
/// are never merged.
pub fn assemble_project_ir(
    inventory: &ProjectSourceInventory,
    results: Vec<FrontendResult>,
) -> Result<ProjectIr, ProjectError> {
    let mut diagnostics = inventory.diagnostics.clone();
    for result in &results {
        diagnostics.extend(result.diagnostics.clone());
    }
    diagnostics
        .sort_by(|a, b| (&a.code, &a.stage, &a.message).cmp(&(&b.code, &b.stage, &b.message)));

    let components: Vec<ProjectIrComponent> = inventory
        .components
        .iter()
        .map(|component| ProjectIrComponent {
            id: component.id.clone(),
            name: component.name.clone(),
            kind: component.kind.clone(),
            root: component.root.clone(),
            parent_id: component.parent_id.clone(),
            language_groups: component.language_groups.clone(),
        })
        .collect();
    let source_map = ProjectSourceMap {
        entries: inventory
            .files
            .iter()
            .map(|file| ProjectSourceMapEntry {
                source_file_id: file.id.clone(),
                relative_path: file.relative_path.clone(),
                language_id: file.language.clone(),
                component_id: file.component_id.clone(),
                group_id: file.group_id.clone(),
                size_bytes: file.size_bytes,
                content_digest: file.content_digest.clone(),
            })
            .collect(),
    };
    let mut language_units = Vec::new();
    let mut project_modules = Vec::new();
    let mut symbols = Vec::new();
    let mut evidence = results
        .iter()
        .flat_map(|result| result.feature_evidence.clone())
        .collect::<Vec<_>>();
    let mut graph_edges = Vec::new();

    for result in &results {
        let unit_id = format!("unit:{}", result.group_id);
        let source_files: Vec<String> = result
            .source_files
            .iter()
            .map(|(id, _)| id.clone())
            .collect();
        language_units.push(SemanticIrUnit {
            id: unit_id.clone(),
            language_id: result.language_id.clone(),
            semantic_profile: result.semantic_profile.clone(),
            frontend_id: result.frontend_id.clone(),
            frontend_version: result.frontend_version.clone(),
            component_id: result.component_id.clone(),
            group_id: result.group_id.clone(),
            ir: result.ir.clone(),
            source_files,
        });
        for (file_id, relative) in &result.source_files {
            let module_id = format!("module:{}:{relative}", result.component_id);
            let module_name = relative.replace('\\', "/");
            project_modules.push(ProjectModule {
                id: module_id.clone(),
                name: module_name.clone(),
                component_id: result.component_id.clone(),
                language_id: result.language_id.clone(),
                unit_id: unit_id.clone(),
                source_file_id: Some(file_id.clone()),
                span: None,
            });
            for (module_index, module) in result.ir.modules.iter().enumerate() {
                for (index, declaration) in module.declarations.iter().enumerate() {
                    let symbol_id = format!(
                        "symbol:{}:{module_id}:{module_index}:{index}:{}",
                        module.name, declaration.name
                    );
                    let qualified_name = format!(
                        "{}::{module_name}::{}",
                        result.component_id, declaration.name
                    );
                    symbols.push(ProjectSymbol {
                        id: symbol_id.clone(),
                        name: declaration.name.clone(),
                        qualified_name,
                        unit_id: unit_id.clone(),
                        module_id: module_id.clone(),
                        component_id: result.component_id.clone(),
                        language_id: result.language_id.clone(),
                        kind: format!("{:?}", declaration.kind),
                        visibility: "public".to_string(),
                        exported: true,
                        span: declaration.span.clone(),
                        resolution: "resolved".to_string(),
                    });
                    evidence.push(feature_evidence(
                        format!("declaration:{symbol_id}"),
                        "semantic-declaration",
                        format!("{} in {}", declaration.name, relative),
                    ));
                }
            }
        }
    }
    language_units.sort_by(|a, b| a.id.cmp(&b.id));
    project_modules.sort_by(|a, b| a.id.cmp(&b.id));
    symbols.sort_by(|a, b| a.id.cmp(&b.id));
    evidence.sort_by(|a, b| a.id.cmp(&b.id));

    let mut by_qualified_name = BTreeMap::<String, Vec<String>>::new();
    for symbol in &symbols {
        by_qualified_name
            .entry(symbol.qualified_name.clone())
            .or_default()
            .push(symbol.id.clone());
    }
    for values in by_qualified_name.values_mut() {
        values.sort();
    }

    let mut nodes = components
        .iter()
        .map(|component| component.id.clone())
        .chain(project_modules.iter().map(|module| module.id.clone()))
        .collect::<Vec<_>>();
    nodes.sort();
    nodes.dedup();
    for edge in &inventory.project_graph.edges {
        if !nodes.contains(&edge.from) || !nodes.contains(&edge.to) {
            continue;
        }
        graph_edges.push(DependencyEdge {
            id: format!("graph:{}:{}:{}", edge.kind, edge.from, edge.to),
            from: edge.from.clone(),
            to: edge.to.clone(),
            kind: edge.kind.clone(),
            provenance: "manifest".to_string(),
            label: edge.label.clone(),
            status: "resolved".to_string(),
        });
    }
    graph_edges.sort_by(|a, b| a.id.cmp(&b.id));
    graph_edges.dedup_by(|a, b| a.id == b.id);

    let contracts: Vec<ExternalContract> = inventory
        .contracts
        .iter()
        .map(|contract| ExternalContract {
            id: contract.id.clone(),
            path: contract.path.clone(),
            kind: contract.kind.clone(),
            title: contract.title.clone(),
            version: contract.version.clone(),
            confidence: contract.confidence,
            source_component_id: None,
            migration_status: "inventoried".to_string(),
        })
        .collect();
    let resources: Vec<ProjectResource> = inventory
        .files
        .iter()
        .filter(|file| {
            matches!(
                file.kind,
                crate::SourceFileKind::Asset | crate::SourceFileKind::Documentation
            )
        })
        .map(|file| ProjectResource {
            id: format!("resource:{}", file.id),
            path: file.relative_path.clone(),
            kind: format!("{:?}", file.kind),
            component_id: file.component_id.clone(),
        })
        .collect();
    let configuration_inventory: Vec<ConfigReference> = inventory
        .files
        .iter()
        .filter(|file| {
            matches!(
                file.kind,
                crate::SourceFileKind::Manifest
                    | crate::SourceFileKind::Lockfile
                    | crate::SourceFileKind::Configuration
            )
        })
        .map(|file| ConfigReference {
            id: format!("config:{}", file.id),
            path: file.relative_path.clone(),
            kind: format!("{:?}", file.kind),
            component_id: file.component_id.clone(),
        })
        .collect();

    let project_ir = ProjectIr {
        schema_version: PROJECT_IR_SCHEMA_VERSION,
        metadata: ProjectIrMetadata {
            schema_version: PROJECT_IR_SCHEMA_VERSION,
            ir_version: PROJECT_IR_VERSION.to_string(),
            project_name: inventory.project_root.name.clone(),
            project_root: inventory.project_root.path.clone(),
            source_fingerprint: inventory.fingerprint.clone(),
            generated_by: PROJECT_IR_GENERATOR.to_string(),
        },
        components,
        language_units,
        project_modules,
        symbol_index: SymbolIndex {
            symbols,
            by_qualified_name,
        },
        dependency_graph: ProjectDependencyGraph {
            nodes,
            edges: graph_edges,
            cycles: Vec::new(),
        },
        contracts,
        resources,
        configuration_inventory,
        source_map,
        feature_evidence: evidence,
        diagnostics,
    };
    let validation = project_ir.validate();
    if !validation.is_valid() {
        let messages = validation
            .diagnostics
            .iter()
            .map(|item| format!("{}: {}", item.code, item.message))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(ProjectError::Unsupported(format!(
            "assembled Project IR failed validation: {messages}"
        )));
    }
    Ok(project_ir)
}

/// Machine-readable descriptor catalog for CLI/MCP/docs (status vocabulary included).
pub fn descriptor_catalog() -> serde_json::Value {
    let statuses: BTreeSet<&str> = FEATURE_STATUSES.iter().copied().collect();
    serde_json::json!({
        "schema_version": 1,
        "status_vocabulary": statuses,
        "frontends": FRONTEND_DESCRIPTORS.iter().map(|descriptor| serde_json::json!({
            "language_id": descriptor.language_id,
            "frontend_id": descriptor.frontend_id,
            "display_name": descriptor.display_name,
            "status": descriptor.status.as_str(),
            "semantic_profile": descriptor.semantic_profile,
            "extensions": descriptor.extensions,
            "parser_dependency": descriptor.parser_dependency,
            "parser_license": descriptor.parser_license,
            "native_ffi": descriptor.native_ffi,
            "supports_module_resolution": descriptor.supports_module_resolution,
            "supports_incremental_parsing": descriptor.supports_incremental_parsing,
            "conformance_suite": descriptor.conformance_suite,
            "supported_features": descriptor.supported_features,
            "known_unsupported": descriptor.known_unsupported,
            "inventory_status": frontend_status(descriptor.language_id),
            "canonical": canonical_language_id(descriptor.language_id),
        })).collect::<Vec<_>>(),
    })
}
