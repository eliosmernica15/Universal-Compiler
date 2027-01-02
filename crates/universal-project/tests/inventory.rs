//! Acceptance tests for the multi-language project source inventory.
//!
//! The checked-in fixture is one repository with TypeScript, Python, Go and
//! Java plus Kotlin, JavaScript, Rust, C and Ruby, nested projects, generated
//! output, vendored sources, Unicode and spaced paths, a malformed manifest,
//! an ignored secret and an unsupported language.
//!
//! `Cargo.toml` files are generated in a temporary copy at test runtime: the
//! fixture must never add a nested package to this workspace.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use universal_project::{
    canonical_language_id, frontend_status, read_module_sources, read_module_sources_for_selection,
    read_project_inventory, read_project_inventory_with_options, InventoryOptions, ProjectError,
    ProjectSourceInventory, SourceFileKind, SourceLanguage, SourceSelection,
};

// ---------------------------------------------------------------------------
// Fixture helpers
// ---------------------------------------------------------------------------

struct TempProject {
    path: PathBuf,
}

impl TempProject {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "universal-inventory-{label}-{}-{nonce}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/inventory/acceptance")
}

fn copy_tree(source: &Path, destination: &Path) {
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let file_type = entry.file_type().unwrap();
        let target = destination.join(entry.file_name());
        if file_type.is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            copy_tree(&entry.path(), &target);
        } else if file_type.is_file() {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

/// Copy the acceptance fixture and generate the Cargo workspace there.
fn materialize_acceptance(label: &str) -> TempProject {
    let temp = TempProject::new(label);
    copy_tree(&fixture_root(), temp.path());
    std::fs::write(
        temp.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"rust-tool\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    std::fs::write(
        temp.path().join("rust-tool/Cargo.toml"),
        "[package]\nname = \"rust-tool\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    temp
}

fn acceptance() -> (TempProject, ProjectSourceInventory) {
    let temp = materialize_acceptance("acceptance");
    let inventory = read_project_inventory(temp.path()).unwrap();
    (temp, inventory)
}

fn group_files<'a>(
    inventory: &'a ProjectSourceInventory,
    component_root: &str,
    language: &str,
) -> Option<&'a Vec<String>> {
    let component = if component_root.is_empty() {
        ".".to_string()
    } else {
        component_root.to_string()
    };
    inventory
        .language_group(&format!("group:{component}:{language}"))
        .map(|group| &group.files)
}

fn file_kind(inventory: &ProjectSourceInventory, path: &str) -> SourceFileKind {
    inventory
        .file(path)
        .unwrap_or_else(|| panic!("missing inventory record for {path}"))
        .kind
}

// ---------------------------------------------------------------------------
// Acceptance tests
// ---------------------------------------------------------------------------

#[test]
fn acceptance_fixture_inventories_language_groups_independently() {
    let (_temp, inventory) = acceptance();
    assert_eq!(inventory.schema_version, 1);
    let languages = inventory.language_ids();
    for expected in [
        "typescript",
        "javascript",
        "python",
        "go",
        "java",
        "kotlin",
        "rust",
        "c",
        "ruby",
    ] {
        assert!(
            languages.contains(&expected.to_string()),
            "missing {expected}: {languages:?}"
        );
    }

    // TypeScript stays one group per component, never one flattened group.
    let web = group_files(&inventory, "web", "typescript").unwrap();
    for expected in [
        "file:web/src/app.ts",
        "file:web/src/app.test.ts",
        "file:web/src/café service.ts",
        "file:web/src/データ/日本語.ts",
    ] {
        assert!(
            web.contains(&expected.to_string()),
            "web TS group misses {expected}: {web:?}"
        );
    }
    assert!(group_files(&inventory, "web/packages/ui", "typescript").is_some());
    assert!(group_files(&inventory, "api", "typescript").is_some());

    // JavaScript and TypeScript are distinct languages and groups.
    let javascript = group_files(&inventory, "web", "javascript").unwrap();
    assert!(javascript.contains(&"file:web/src/util.js".to_string()));
    assert!(!javascript.contains(&"file:web/src/app.ts".to_string()));
    assert!(!web.contains(&"file:web/src/util.js".to_string()));

    // Go: tests and vendored sources never join the group.
    let go = group_files(&inventory, "svc", "go").unwrap();
    assert_eq!(go, &vec!["file:svc/cmd/server.go".to_string()]);

    // Python: generated output and case-variant extensions never join.
    let python = group_files(&inventory, "api", "python").unwrap();
    assert_eq!(
        python,
        &vec![
            "file:api/src/main.py".to_string(),
            "file:api/src/models.py".to_string(),
            "file:api/src/test_main.py".to_string(),
        ]
    );

    // Kotlin is never conflated with Java.
    assert!(group_files(&inventory, "jvm", "kotlin").is_some());
    let jvm_java = group_files(&inventory, "jvm", "java").unwrap();
    assert!(!jvm_java.contains(&"file:jvm/src/main/kotlin/com/example/App.kt".to_string()));
    assert!(group_files(&inventory, "jvm/core", "java").is_some());

    // Unsupported-but-identified language still gets its own group.
    let ruby = inventory.language_group("group:.:ruby").unwrap();
    assert_eq!(ruby.frontend_status, "IDENTIFIED");
    assert_eq!(frontend_status("ruby"), "IDENTIFIED");
    assert!(inventory
        .file("scripts/tool.rb")
        .unwrap()
        .group_id
        .is_some());
    assert!(!inventory.file("scripts/tool.rb").unwrap().translatable);
}

#[test]
fn acceptance_fixture_keeps_component_boundaries() {
    let (_temp, inventory) = acceptance();
    let ids = inventory
        .components
        .iter()
        .map(|component| component.id.as_str())
        .collect::<BTreeSet<_>>();
    for expected in [
        "component:.",
        "component:web",
        "component:web/packages/ui",
        "component:api",
        "component:svc",
        "component:jvm",
        "component:jvm/core",
        "component:rust-tool",
    ] {
        assert!(
            ids.contains(expected),
            "missing component {expected}: {ids:?}"
        );
    }
    // A package.json inside a test fixture never creates a component.
    assert!(!ids
        .iter()
        .any(|id| id.contains("web/tests/fixtures/sample")));

    assert_eq!(
        inventory
            .component("component:web/packages/ui")
            .unwrap()
            .parent_id
            .as_deref(),
        Some("component:web")
    );
    assert_eq!(
        inventory
            .component("component:jvm/core")
            .unwrap()
            .parent_id
            .as_deref(),
        Some("component:jvm")
    );
    assert_eq!(
        inventory
            .component("component:web")
            .unwrap()
            .parent_id
            .as_deref(),
        Some("component:.")
    );

    // Workspace membership comes from the existing workspace-member logic.
    assert!(
        inventory
            .component("component:web/packages/ui")
            .unwrap()
            .workspace_member
    );
    assert!(
        inventory
            .component("component:rust-tool")
            .unwrap()
            .workspace_member
    );
    assert!(
        !inventory
            .component("component:web")
            .unwrap()
            .workspace_member
    );

    // Files belong to their deepest component.
    assert_eq!(
        inventory
            .file("web/src/app.ts")
            .unwrap()
            .component_id
            .as_deref(),
        Some("component:web")
    );
    assert_eq!(
        inventory
            .file("web/packages/ui/src/button.tsx")
            .unwrap()
            .component_id
            .as_deref(),
        Some("component:web/packages/ui")
    );

    // Containment and local dependency edges are part of the project graph.
    assert!(inventory.project_graph.edges.iter().any(|edge| {
        edge.kind == "contains"
            && edge.from == "component:web"
            && edge.to == "component:web/packages/ui"
    }));
    let jvm = inventory.component("component:jvm").unwrap();
    assert!(jvm
        .dependencies
        .iter()
        .any(|edge| { edge.to == "component:jvm/core" && edge.dependency == "maven-module" }));
}

#[test]
fn acceptance_fixture_classifies_non_source_files() {
    let (_temp, inventory) = acceptance();
    for (path, kind) in [
        ("web/src/types.d.ts", SourceFileKind::Generated),
        ("web/src/bundle.min.js", SourceFileKind::Generated),
        ("web/src/app.js.map", SourceFileKind::Generated),
        ("api/dist/main.generated.py", SourceFileKind::Generated),
        (
            "svc/vendor/example.com/lib/lib.go",
            SourceFileKind::Vendored,
        ),
        ("secrets/.env", SourceFileKind::Secret),
        ("docs/guide.md", SourceFileKind::Documentation),
        ("assets/logo.png", SourceFileKind::Asset),
        ("web/tsconfig.json", SourceFileKind::Configuration),
        ("web/.eslintrc.json", SourceFileKind::Configuration),
        ("svc/go.mod", SourceFileKind::Manifest),
        ("api/openapi.json", SourceFileKind::Configuration),
        (
            "web/packages/ui/src/button.tsx",
            SourceFileKind::SupportedSource,
        ),
        ("web/src/util.js", SourceFileKind::IdentifiedOnlySource),
        ("scripts/tool.rb", SourceFileKind::IdentifiedOnlySource),
        ("api/src/LEGACY.PY", SourceFileKind::IdentifiedOnlySource),
    ] {
        assert_eq!(file_kind(&inventory, path), kind, "wrong kind for {path}");
    }

    // Secrets are never hashed, grouped or convertible.
    let secret = inventory.file("secrets/.env").unwrap();
    assert_eq!(secret.content_digest, None);
    assert_eq!(secret.encoding_status.id(), "not-checked");
    assert!(!secret.translatable);
    assert_eq!(secret.group_id, None);

    // Generated and vendored files are never double-counted as source.
    for path in [
        "web/src/types.d.ts",
        "web/src/bundle.min.js",
        "web/src/app.js.map",
        "api/dist/main.generated.py",
        "svc/vendor/example.com/lib/lib.go",
    ] {
        let file = inventory.file(path).unwrap();
        assert_eq!(file.group_id, None, "{path} was grouped");
        assert!(!file.translatable, "{path} was convertible");
    }

    // Binary asset keeps a fingerprint but reports non-UTF-8 content.
    let logo = inventory.file("assets/logo.png").unwrap();
    assert_eq!(logo.encoding_status.id(), "non-utf-8");
    assert!(logo.content_digest.is_some());

    // Pruned dependency directories are reported, not silently dropped.
    assert!(inventory.diagnostics.iter().any(|diagnostic| {
        diagnostic.code == "pruned-directory" && diagnostic.message.contains("node_modules")
    }));
    assert!(inventory
        .files
        .iter()
        .all(|file| !file.relative_path.starts_with("web/node_modules/")));

    // No non-source category is ever convertible.
    for file in &inventory.files {
        if matches!(
            file.kind,
            SourceFileKind::Manifest
                | SourceFileKind::Lockfile
                | SourceFileKind::Configuration
                | SourceFileKind::Asset
                | SourceFileKind::Documentation
                | SourceFileKind::Generated
                | SourceFileKind::Vendored
                | SourceFileKind::Secret
                | SourceFileKind::Ignored
                | SourceFileKind::Unknown
        ) {
            assert!(!file.translatable, "{} was convertible", file.relative_path);
        }
        if file.translatable {
            assert!(
                file.group_id.is_some(),
                "{} has no group",
                file.relative_path
            );
            assert!(matches!(
                file.kind,
                SourceFileKind::SupportedSource | SourceFileKind::TestFixture
            ));
        }
    }
}

#[test]
fn acceptance_fixture_reports_malformed_manifest_without_losing_boundaries() {
    let (_temp, inventory) = acceptance();
    let malformed = inventory
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.code == "malformed-manifest")
        .collect::<Vec<_>>();
    assert!(
        malformed
            .iter()
            .any(|diagnostic| diagnostic.message.contains("api/package.json")),
        "no diagnostic for api/package.json: {:?}",
        inventory.diagnostics
    );
    // The component still exists from the manifest name alone, and both
    // languages of that component are still inventoried.
    assert!(inventory.component("component:api").is_some());
    assert!(group_files(&inventory, "api", "python").is_some());
    assert!(group_files(&inventory, "api", "typescript").is_some());
}

#[test]
fn acceptance_fixture_selection_is_respected() {
    let (_temp, inventory) = acceptance();

    let python = SourceSelection::LanguageIds(vec!["python".to_string()])
        .resolve(&inventory)
        .unwrap();
    assert_eq!(
        python.selected_paths,
        vec![
            "api/src/main.py".to_string(),
            "api/src/models.py".to_string(),
            "api/src/test_main.py".to_string(),
        ]
    );
    assert_eq!(python.languages, vec!["python".to_string()]);
    assert_eq!(python.language_groups.len(), 1);

    let web = SourceSelection::ComponentIds(vec!["component:web".to_string()])
        .resolve(&inventory)
        .unwrap();
    assert_eq!(
        web.selected_paths,
        vec![
            "web/src/app.test.ts".to_string(),
            "web/src/app.ts".to_string(),
            "web/src/café service.ts".to_string(),
            "web/src/データ/日本語.ts".to_string(),
        ]
    );
    assert!(!web
        .selected_paths
        .contains(&"web/packages/ui/src/button.tsx".to_string()));

    let patterns = SourceSelection::IncludeExcludePaths {
        include: vec!["web/**".to_string()],
        exclude: vec!["web/**/*.test.ts".to_string()],
    }
    .resolve(&inventory)
    .unwrap();
    assert!(patterns
        .selected_paths
        .contains(&"web/packages/ui/src/button.tsx".to_string()));
    assert!(patterns
        .selected_paths
        .contains(&"web/src/app.ts".to_string()));
    assert!(!patterns
        .selected_paths
        .contains(&"web/src/app.test.ts".to_string()));

    let explicit = SourceSelection::ExplicitFiles(vec!["api/src/main.py".to_string()])
        .resolve(&inventory)
        .unwrap();
    assert_eq!(explicit.selected_paths, vec!["api/src/main.py".to_string()]);

    // Combined selectors intersect and excludes win.
    let combined = universal_project::SelectionRequest {
        components: vec!["component:web".to_string()],
        languages: vec!["typescript".to_string()],
        include: Vec::new(),
        exclude: vec!["web/**/*.test.ts".to_string()],
        files: Vec::new(),
    }
    .resolve(&inventory)
    .unwrap();
    assert!(combined
        .selected_paths
        .contains(&"web/src/app.ts".to_string()));
    assert!(!combined
        .selected_paths
        .contains(&"web/src/app.test.ts".to_string()));

    // JavaScript has a PARTIAL (JSDoc) frontend: explicitly selecting it
    // resolves its non-generated files so the frontend can accept typed
    // input or refuse untyped input, instead of the language being silently
    // dropped from mixed selections.
    let javascript = SourceSelection::LanguageIds(vec!["javascript".to_string()])
        .resolve(&inventory)
        .unwrap();
    assert!(
        javascript
            .selected_paths
            .contains(&"web/src/util.js".to_string()),
        "{:?}",
        javascript.selected_paths
    );
    assert!(
        !javascript
            .selected_paths
            .iter()
            .any(|path| path.contains("bundle.min.js")),
        "{:?}",
        javascript.selected_paths
    );

    // A language with no wired frontend resolves to nothing.
    assert!(SourceSelection::LanguageIds(vec!["ruby".to_string()])
        .resolve(&inventory)
        .is_err());
    assert!(
        SourceSelection::LanguageIds(vec!["not-a-language".to_string()])
            .resolve(&inventory)
            .is_err()
    );
    assert!(
        SourceSelection::ComponentIds(vec!["component:missing".to_string()])
            .resolve(&inventory)
            .is_err()
    );
}

#[test]
fn acceptance_fixture_selection_rejects_unsafe_and_non_convertible_paths() {
    let (_temp, inventory) = acceptance();
    for path in [
        "../outside.py",
        "/etc/passwd",
        "C:/outside.py",
        "web/../api/src/main.py",
    ] {
        let error = SourceSelection::ExplicitFiles(vec![path.to_string()])
            .resolve(&inventory)
            .unwrap_err();
        assert!(
            matches!(error, ProjectError::UnsafePath),
            "{path} produced {error:?}"
        );
    }
    let error = SourceSelection::IncludeExcludePaths {
        include: vec!["../**".to_string()],
        exclude: Vec::new(),
    }
    .resolve(&inventory)
    .unwrap_err();
    assert!(matches!(error, ProjectError::UnsafePath));

    let error = SourceSelection::IncludeExcludePaths {
        include: vec!["web/{a,b}/**".to_string()],
        exclude: Vec::new(),
    }
    .resolve(&inventory)
    .unwrap_err();
    assert!(matches!(error, ProjectError::Unsupported(_)));

    for path in [
        "secrets/.env",
        "web/src/types.d.ts",
        "svc/vendor/example.com/lib/lib.go",
        "missing.py",
        "web/src/APP.TS",
    ] {
        let error = SourceSelection::ExplicitFiles(vec![path.to_string()])
            .resolve(&inventory)
            .unwrap_err();
        assert!(
            matches!(error, ProjectError::Unsupported(_)),
            "{path} produced {error:?}"
        );
    }

    let error = SourceSelection::ExplicitFiles(vec![
        "api/src/main.py".to_string(),
        "api/src/main.py".to_string(),
    ])
    .resolve(&inventory)
    .unwrap_err();
    assert!(matches!(error, ProjectError::Unsupported(_)));
}

#[test]
fn acceptance_fixture_mixed_conversion_still_refuses_and_single_group_converts() {
    let (temp, _inventory) = acceptance();
    let project = temp.path();

    // Existing reader: mixed projects still refuse.
    let error = read_module_sources(project).unwrap_err();
    assert!(matches!(error, ProjectError::Unsupported(_)), "{error:?}");
    // AllSupported delegates to the existing reader, so it refuses identically.
    assert!(read_module_sources_for_selection(project, &SourceSelection::AllSupported).is_err());

    // A selection resolving to one group converts.
    let (language, sources) = read_module_sources_for_selection(
        project,
        &SourceSelection::LanguageIds(vec!["python".to_string()]),
    )
    .unwrap();
    assert_eq!(language, SourceLanguage::Python);
    assert_eq!(
        sources
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        vec![
            "api/src/main.py",
            "api/src/models.py",
            "api/src/test_main.py"
        ]
    );

    let (language, _) = read_module_sources_for_selection(
        project,
        &SourceSelection::ComponentIds(vec!["component:web".to_string()]),
    )
    .unwrap();
    assert_eq!(language, SourceLanguage::TypeScript);

    let (language, sources) = read_module_sources_for_selection(
        project,
        &SourceSelection::LanguageIds(vec!["go".to_string()]),
    )
    .unwrap();
    assert_eq!(language, SourceLanguage::Go);
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].0, "svc/cmd/server.go");

    // Several groups of one language are still ambiguous.
    let error = read_module_sources_for_selection(
        project,
        &SourceSelection::LanguageIds(vec!["typescript".to_string()]),
    )
    .unwrap_err();
    assert!(matches!(error, ProjectError::Unsupported(_)), "{error:?}");
}

#[test]
fn single_language_selection_matches_existing_reader_exactly() {
    for (label, relative, content) in [
        (
            "typescript",
            "src/app.ts",
            "export const value: number = 1;\n",
        ),
        (
            "python",
            "pkg/main.py",
            "def value() -> int:\n    return 1\n",
        ),
    ] {
        let temp = TempProject::new(label);
        std::fs::create_dir_all(temp.path().join(relative).parent().unwrap()).unwrap();
        std::fs::write(temp.path().join(relative), content).unwrap();
        let existing = read_module_sources(temp.path()).unwrap();
        let selected =
            read_module_sources_for_selection(temp.path(), &SourceSelection::AllSupported).unwrap();
        assert_eq!(existing, selected, "AllSupported changed {label} behavior");
    }
}

#[test]
fn acceptance_fixture_unicode_and_spaced_paths_survive() {
    let (_temp, inventory) = acceptance();
    for path in ["web/src/café service.ts", "web/src/データ/日本語.ts"] {
        let file = inventory
            .file(path)
            .unwrap_or_else(|| panic!("missing {path}"));
        assert_eq!(file.encoding_status.id(), "utf-8");
        assert!(file.content_digest.is_some());
        assert!(file.size_bytes > 0);
        assert_eq!(file.language.as_deref(), Some("typescript"));
    }
    // The path with a space and the Unicode directory both reach the group.
    let web = group_files(&inventory, "web", "typescript").unwrap();
    assert!(web.contains(&"file:web/src/café service.ts".to_string()));
    assert!(web.contains(&"file:web/src/データ/日本語.ts".to_string()));
}

#[test]
fn acceptance_fixture_fingerprint_is_deterministic_and_content_sensitive() {
    let first = materialize_acceptance("fingerprint-a");
    let first_inventory = read_project_inventory(first.path()).unwrap();
    let repeated = read_project_inventory(first.path()).unwrap();
    assert_eq!(first_inventory.fingerprint, repeated.fingerprint);
    assert_eq!(first_inventory, repeated);

    // Same content in a differently named root directory: same fingerprint.
    let second = materialize_acceptance("fingerprint-b");
    let second_inventory = read_project_inventory(second.path()).unwrap();
    assert_eq!(first_inventory.fingerprint, second_inventory.fingerprint);

    // One changed source byte changes the fingerprint.
    let mut content = std::fs::read_to_string(second.path().join("web/src/app.ts")).unwrap();
    content.push_str("export const extra = 1;\n");
    std::fs::write(second.path().join("web/src/app.ts"), content).unwrap();
    let changed = read_project_inventory(second.path()).unwrap();
    assert_ne!(first_inventory.fingerprint, changed.fingerprint);
}

#[test]
fn acceptance_fixture_records_dependencies_and_contracts() {
    let (_temp, inventory) = acceptance();
    let find = |ecosystem: &str, name: &str| {
        inventory
            .dependencies
            .iter()
            .find(|dependency| dependency.ecosystem == ecosystem && dependency.name == name)
            .unwrap_or_else(|| panic!("missing {ecosystem} dependency {name}"))
    };
    assert_eq!(
        find("npm", "react").component_id.as_deref(),
        Some("component:web")
    );
    assert_eq!(
        find("python", "requests").component_id.as_deref(),
        Some("component:api")
    );
    assert_eq!(
        find("go", "example.com/dep").component_id.as_deref(),
        Some("component:svc")
    );
    assert_eq!(
        find("maven", "junit").component_id.as_deref(),
        Some("component:jvm")
    );

    let contract = inventory
        .contracts
        .iter()
        .find(|contract| contract.path == "api/openapi.json")
        .expect("openapi contract");
    assert_eq!(contract.kind, "openapi");
}

#[test]
fn ambiguous_extensions_need_an_explicit_override() {
    let temp = materialize_acceptance("override");
    let default_inventory = read_project_inventory(temp.path()).unwrap();
    assert_eq!(
        default_inventory
            .file("native/include/shape.h")
            .unwrap()
            .language
            .as_deref(),
        Some("c")
    );

    let options = InventoryOptions::default()
        .with_extension_override("h", "cpp")
        .unwrap();
    let overridden = read_project_inventory_with_options(temp.path(), &options).unwrap();
    assert_eq!(
        overridden
            .file("native/include/shape.h")
            .unwrap()
            .language
            .as_deref(),
        Some("cpp")
    );
    // The override is safe: it never turns a .h into convertible source.
    assert!(
        !overridden
            .file("native/include/shape.h")
            .unwrap()
            .translatable
    );

    assert!(InventoryOptions::default()
        .with_extension_override("h", "not-a-language")
        .is_err());
}

#[test]
fn language_ids_are_canonical_and_case_insensitive() {
    assert_eq!(canonical_language_id("TypeScript"), Some("typescript"));
    assert_eq!(canonical_language_id("javascript"), Some("javascript"));
    assert_eq!(canonical_language_id("kotlin"), Some("kotlin"));
    assert_eq!(canonical_language_id("ts"), None);
    assert_eq!(canonical_language_id(""), None);
    assert_eq!(frontend_status("typescript"), "SEMANTIC");
    assert_eq!(frontend_status("javascript"), "PARTIAL");
    assert_eq!(frontend_status("kotlin"), "SEMANTIC");
    assert_eq!(frontend_status("dart"), "SEMANTIC");
    assert_eq!(frontend_status("swift"), "SEMANTIC");
    assert_eq!(frontend_status("scala"), "SEMANTIC");
    assert_eq!(frontend_status("zig"), "SEMANTIC");
    assert_eq!(frontend_status("php"), "SEMANTIC");
    assert_eq!(frontend_status("vbnet"), "SEMANTIC");
    assert_eq!(frontend_status("objective-c"), "SEMANTIC");
    assert_eq!(frontend_status("css"), "IDENTIFIED");
    assert_eq!(frontend_status("unknown-language"), "UNSUPPORTED");
}
