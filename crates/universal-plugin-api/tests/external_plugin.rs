use universal_plugin_api::{
    validate_backend_output_confined, validate_frontend_consumed_files, validate_generated_files,
    validate_manifest, BuildProvider, CommandPlan, CommandPurpose, Dependency, DependencyMapper,
    DependencyResolution, FormatterProvider, FrameworkDetection, FrameworkFrontend, FrontendScope,
    GeneratedFile, LanguageFrontend, Plugin, PluginError, PluginKind, PluginManifest,
    PluginSignature, PluginTrust, ProjectSnapshot, SourceFile, StagedFile, TargetBackend,
    ValidationDiagnostic, ValidationReport, ValidationSeverity, ValidationStatus, Validator,
    PLUGIN_API_VERSION, PLUGIN_SIGNATURE_ALGORITHM,
};
use universal_plugin_conformance::{
    check_backend, check_backend_output_confined, check_build_provider, check_confined_backend,
    check_dependency_mapper, check_formatter_provider, check_framework_frontend, check_frontend,
    check_frontend_consumed_files, check_frontend_scope, check_signature, check_validator,
    BackendCase, BackendExpectation, BuildProviderCase, ConfinedBackendCase, DependencyCase,
    ExpectedOutput, ExpectedPluginError, FormatterProviderCase, FrameworkCase, FrontendCase,
    FrontendExpectation, ValidatorCase,
};

#[derive(Debug, PartialEq, Eq)]
struct TestIr {
    declarations: Vec<String>,
}

struct TestFrontend {
    manifest: PluginManifest,
}

impl Plugin for TestFrontend {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }
}

impl LanguageFrontend for TestFrontend {
    type Ir = TestIr;

    fn parse(&self, project: &ProjectSnapshot) -> Result<Self::Ir, PluginError> {
        let declarations = project
            .files
            .iter()
            .filter(|file| file.contents.starts_with("record "))
            .map(|file| {
                file.contents
                    .trim_start_matches("record ")
                    .trim()
                    .to_string()
            })
            .collect::<Vec<_>>();
        if declarations.is_empty() {
            return Err(PluginError::Unsupported(
                "no record declarations were provided".to_string(),
            ));
        }
        Ok(TestIr { declarations })
    }
}

struct TestBackend {
    manifest: PluginManifest,
}

impl Plugin for TestBackend {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }
}

impl TargetBackend<TestIr> for TestBackend {
    fn generate(&self, ir: &TestIr) -> Result<Vec<GeneratedFile>, PluginError> {
        let files = ir
            .declarations
            .iter()
            .map(|declaration| GeneratedFile {
                relative_path: format!("generated/{declaration}.txt"),
                contents: format!("generated:{declaration}"),
            })
            .collect();
        Ok(files)
    }
}

struct TestFrameworkFrontend {
    manifest: PluginManifest,
}

impl Plugin for TestFrameworkFrontend {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }
}

impl FrameworkFrontend for TestFrameworkFrontend {
    fn detect(&self, project: &ProjectSnapshot) -> Result<Vec<FrameworkDetection>, PluginError> {
        if project.files.iter().any(|file| file.path == "package.json") {
            Ok(vec![FrameworkDetection {
                framework: "test-framework".to_string(),
                evidence: vec!["package.json".to_string()],
            }])
        } else {
            Err(PluginError::Unsupported(
                "test framework manifest was not found".to_string(),
            ))
        }
    }
}

struct TestDependencyMapper {
    manifest: PluginManifest,
}

impl Plugin for TestDependencyMapper {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }
}

impl DependencyMapper for TestDependencyMapper {
    fn map(&self, source: &Dependency) -> Result<DependencyResolution, PluginError> {
        if source.name == "legacy-http" {
            Ok(DependencyResolution::Adapter {
                target: Dependency {
                    name: "test-http".to_string(),
                    version_requirement: Some("^1".to_string()),
                },
                adapter: "legacy-http-compat".to_string(),
            })
        } else {
            Err(PluginError::Unsupported(
                "dependency has no target mapping".to_string(),
            ))
        }
    }
}

struct TestBuildProvider {
    manifest: PluginManifest,
    working_directory: String,
}

impl Plugin for TestBuildProvider {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }
}

impl BuildProvider for TestBuildProvider {
    fn plan_commands(&self, project: &ProjectSnapshot) -> Result<Vec<CommandPlan>, PluginError> {
        if project.files.is_empty() {
            return Err(PluginError::Unsupported(
                "empty projects cannot be built".to_string(),
            ));
        }
        Ok(vec![CommandPlan {
            purpose: CommandPurpose::Test,
            executable: "cargo".to_string(),
            arguments: vec!["test".to_string()],
            working_directory: self.working_directory.clone(),
        }])
    }
}

struct TestFormatterProvider {
    manifest: PluginManifest,
}

impl Plugin for TestFormatterProvider {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }
}

impl FormatterProvider for TestFormatterProvider {
    fn plan_format(&self, generated_paths: &[String]) -> Result<Vec<CommandPlan>, PluginError> {
        if generated_paths.is_empty() {
            return Err(PluginError::InvalidInput(
                "at least one generated path is required".to_string(),
            ));
        }
        Ok(vec![CommandPlan {
            purpose: CommandPurpose::Format,
            executable: "rustfmt".to_string(),
            arguments: generated_paths.to_vec(),
            working_directory: ".".to_string(),
        }])
    }
}

struct TestValidator {
    manifest: PluginManifest,
    spoof_path: Option<String>,
}

impl Plugin for TestValidator {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }
}

impl Validator for TestValidator {
    fn validate(&self, staged: &[StagedFile]) -> Result<ValidationReport, PluginError> {
        let mut diagnostics = Vec::new();
        for file in staged {
            if file.contents.contains("TODO") {
                diagnostics.push(ValidationDiagnostic {
                    severity: ValidationSeverity::Warning,
                    code: "todo-marker".to_string(),
                    path: file.path.clone(),
                    line: Some(1),
                    column: Some(1),
                    message: "TODO marker found".to_string(),
                    blocks_publication: false,
                });
            }
        }
        if let Some(path) = &self.spoof_path {
            diagnostics.push(ValidationDiagnostic {
                severity: ValidationSeverity::Error,
                code: "spoofed-path".to_string(),
                path: path.clone(),
                line: None,
                column: None,
                message: "reported a path the host never staged".to_string(),
                blocks_publication: false,
            });
        }
        Ok(ValidationReport {
            status: ValidationStatus::Passed,
            diagnostics,
        })
    }
}

fn manifest(
    id: &str,
    kind: PluginKind,
    source: Option<&str>,
    target: Option<&str>,
) -> PluginManifest {
    PluginManifest {
        id: id.to_string(),
        version: "0.1.0".to_string(),
        api_version: PLUGIN_API_VERSION,
        kind,
        source: source.map(str::to_string),
        target: target.map(str::to_string),
        language_or_framework_versions: vec!["test-1".to_string()],
        capabilities: vec!["test-conformance".to_string()],
        license: "MIT".to_string(),
        trust: PluginTrust::ThirdParty,
        dependencies: Vec::new(),
        toolchain_requirements: Vec::new(),
        conformance_suite: vec!["public-api-pipeline".to_string()],
    }
}

#[test]
fn independently_implemented_frontend_and_backend_pass_public_contract() {
    let frontend = TestFrontend {
        manifest: manifest(
            "test-record-frontend",
            PluginKind::LanguageFrontend,
            Some("test-record"),
            None,
        ),
    };
    let backend = TestBackend {
        manifest: manifest(
            "test-text-backend",
            PluginKind::TargetBackend,
            None,
            Some("test-text"),
        ),
    };
    validate_manifest(frontend.manifest()).unwrap();
    validate_manifest(backend.manifest()).unwrap();
    assert!(check_frontend(&frontend, &[]).is_err());
    assert!(check_backend(&backend, &[]).is_err());

    let ir = frontend
        .parse(&ProjectSnapshot {
            files: vec![SourceFile {
                path: "model.src".to_string(),
                contents: "record User".to_string(),
            }],
        })
        .unwrap();
    let generated = backend.generate(&ir).unwrap();
    assert_eq!(generated.len(), 1);
    assert_eq!(generated[0].relative_path, "generated/User.txt");
    generated[0].validate_path().unwrap();

    check_frontend(
        &frontend,
        &[
            FrontendCase {
                name: "parses record declaration".to_string(),
                project: ProjectSnapshot {
                    files: vec![SourceFile {
                        path: "model.src".to_string(),
                        contents: "record User".to_string(),
                    }],
                },
                expected: FrontendExpectation::Parsed(TestIr {
                    declarations: vec!["User".to_string()],
                }),
            },
            FrontendCase {
                name: "rejects empty project".to_string(),
                project: ProjectSnapshot { files: Vec::new() },
                expected: FrontendExpectation::Error(ExpectedPluginError::Unsupported),
            },
        ],
    )
    .unwrap();
    check_backend(
        &backend,
        &[BackendCase {
            name: "generates record file".to_string(),
            ir: TestIr {
                declarations: vec!["User".to_string()],
            },
            expected: BackendExpectation::Generated(vec![GeneratedFile {
                relative_path: "generated/User.txt".to_string(),
                contents: "generated:User".to_string(),
            }]),
        }],
    )
    .unwrap();
}

#[test]
fn independent_framework_dependency_and_command_providers_pass_contract() {
    let project = ProjectSnapshot {
        files: vec![SourceFile {
            path: "package.json".to_string(),
            contents: "{}".to_string(),
        }],
    };
    let framework = TestFrameworkFrontend {
        manifest: manifest(
            "test-framework-frontend",
            PluginKind::FrameworkFrontend,
            Some("test-record"),
            None,
        ),
    };
    assert!(check_framework_frontend(&framework, &[]).is_err());
    check_framework_frontend(
        &framework,
        &[
            FrameworkCase {
                name: "detects framework evidence".to_string(),
                project: project.clone(),
                expected: ExpectedOutput::Output(vec![FrameworkDetection {
                    framework: "test-framework".to_string(),
                    evidence: vec!["package.json".to_string()],
                }]),
            },
            FrameworkCase {
                name: "reports unsupported project".to_string(),
                project: ProjectSnapshot { files: Vec::new() },
                expected: ExpectedOutput::Error(ExpectedPluginError::Unsupported),
            },
        ],
    )
    .unwrap();

    let dependency_mapper = TestDependencyMapper {
        manifest: manifest(
            "test-dependency-mapper",
            PluginKind::DependencyMapper,
            Some("legacy-ecosystem"),
            Some("test-ecosystem"),
        ),
    };
    assert!(check_dependency_mapper(&dependency_mapper, &[]).is_err());
    check_dependency_mapper(
        &dependency_mapper,
        &[DependencyCase {
            name: "maps dependency through adapter".to_string(),
            source: Dependency {
                name: "legacy-http".to_string(),
                version_requirement: None,
            },
            expected: ExpectedOutput::Output(DependencyResolution::Adapter {
                target: Dependency {
                    name: "test-http".to_string(),
                    version_requirement: Some("^1".to_string()),
                },
                adapter: "legacy-http-compat".to_string(),
            }),
        }],
    )
    .unwrap();

    let build_provider = TestBuildProvider {
        manifest: manifest("test-build-provider", PluginKind::BuildProvider, None, None),
        working_directory: ".".to_string(),
    };
    assert!(check_build_provider(&build_provider, &[]).is_err());
    let build_case = BuildProviderCase {
        name: "plans a test command".to_string(),
        project,
        expected: ExpectedOutput::Output(vec![CommandPlan {
            purpose: CommandPurpose::Test,
            executable: "cargo".to_string(),
            arguments: vec!["test".to_string()],
            working_directory: ".".to_string(),
        }]),
    };
    check_build_provider(&build_provider, std::slice::from_ref(&build_case)).unwrap();

    let unsafe_build_provider = TestBuildProvider {
        manifest: manifest(
            "test-unsafe-build-provider",
            PluginKind::BuildProvider,
            None,
            None,
        ),
        working_directory: "../outside".to_string(),
    };
    let failures = check_build_provider(&unsafe_build_provider, &[build_case]).unwrap_err();
    assert!(failures[0].message.contains("command plan"));

    let formatter = TestFormatterProvider {
        manifest: manifest(
            "test-formatter-provider",
            PluginKind::FormatterProvider,
            None,
            None,
        ),
    };
    assert!(check_formatter_provider(&formatter, &[]).is_err());
    check_formatter_provider(
        &formatter,
        &[FormatterProviderCase {
            name: "plans formatting for generated files".to_string(),
            generated_paths: vec!["src/lib.rs".to_string()],
            expected: ExpectedOutput::Output(vec![CommandPlan {
                purpose: CommandPurpose::Format,
                executable: "rustfmt".to_string(),
                arguments: vec!["src/lib.rs".to_string()],
                working_directory: ".".to_string(),
            }]),
        }],
    )
    .unwrap();
}

#[test]
fn independent_validator_passes_the_public_contract_and_rejects_spoofed_paths() {
    let validator = TestValidator {
        manifest: manifest("test-validator", PluginKind::Validator, None, None),
        spoof_path: None,
    };
    assert!(check_validator(&validator, &[]).is_err());
    check_validator(
        &validator,
        &[ValidatorCase {
            name: "warns about a TODO marker".to_string(),
            staged: vec![StagedFile {
                path: "backend/models.py".to_string(),
                contents: "class User:  # TODO\n".to_string(),
            }],
            expected: ExpectedOutput::Output(ValidationReport {
                status: ValidationStatus::Passed,
                diagnostics: vec![ValidationDiagnostic {
                    severity: ValidationSeverity::Warning,
                    code: "todo-marker".to_string(),
                    path: "backend/models.py".to_string(),
                    line: Some(1),
                    column: Some(1),
                    message: "TODO marker found".to_string(),
                    blocks_publication: false,
                }],
            }),
        }],
    )
    .unwrap();

    let spoofing = TestValidator {
        manifest: manifest("test-spoofing-validator", PluginKind::Validator, None, None),
        spoof_path: Some("../outside.py".to_string()),
    };
    let failures = check_validator(
        &spoofing,
        &[ValidatorCase {
            name: "reports an unstaged path".to_string(),
            staged: vec![StagedFile {
                path: "backend/models.py".to_string(),
                contents: String::new(),
            }],
            expected: ExpectedOutput::Output(ValidationReport {
                status: ValidationStatus::Passed,
                diagnostics: Vec::new(),
            }),
        }],
    )
    .unwrap_err();
    assert!(failures[0].message.contains("output contract"));

    let report = ValidationReport {
        status: ValidationStatus::Passed,
        diagnostics: vec![ValidationDiagnostic {
            severity: ValidationSeverity::Error,
            code: "error".to_string(),
            path: "backend/models.py".to_string(),
            line: None,
            column: None,
            message: "error that claims not to block".to_string(),
            blocks_publication: false,
        }],
    };
    assert!(report.blocks_publication());
}

#[test]
fn independent_plugin_signature_satisfies_the_public_signing_contract() {
    let key_id = "a".repeat(64);
    let signature = PluginSignature {
        algorithm: PLUGIN_SIGNATURE_ALGORITHM.to_string(),
        key_id: key_id.clone(),
        public_key: "b".repeat(64),
        signature: "c".repeat(128),
    };
    signature.validate_format().unwrap();
    check_signature(Some(&signature), std::slice::from_ref(&key_id), true).unwrap();
    assert!(check_signature(None, &[], true).is_err());
    assert!(check_signature(Some(&signature), &["d".repeat(64)], false).is_err());

    let serialized = serde_json::to_value(&signature).unwrap();
    assert_eq!(serialized["algorithm"], "ed25519");
    assert_eq!(serialized["key_id"], key_id);
}

#[test]
fn independent_plugin_reports_unsupported_input_and_host_rejects_unsafe_output() {
    let frontend = TestFrontend {
        manifest: manifest(
            "test-record-frontend",
            PluginKind::LanguageFrontend,
            Some("test-record"),
            None,
        ),
    };
    let error = frontend
        .parse(&ProjectSnapshot { files: Vec::new() })
        .unwrap_err();
    assert!(matches!(error, PluginError::Unsupported(_)));

    let backend = TestBackend {
        manifest: manifest(
            "test-text-backend",
            PluginKind::TargetBackend,
            None,
            Some("test-text"),
        ),
    };
    let generated = backend
        .generate(&TestIr {
            declarations: vec!["../escape".to_string()],
        })
        .unwrap();
    assert!(validate_generated_files(&generated).is_err());
    let failures = check_backend(
        &backend,
        &[BackendCase {
            name: "rejects unsafe generated path".to_string(),
            ir: TestIr {
                declarations: vec!["../escape".to_string()],
            },
            expected: BackendExpectation::Generated(generated),
        }],
    )
    .unwrap_err();
    assert!(failures[0].message.contains("output contract"));
}

#[test]
fn independent_scoped_frontend_and_confined_backend_pass_public_helpers() {
    let scope = FrontendScope {
        component_id: Some("payments".to_string()),
        group_id: Some("payments-python".to_string()),
        language_id: Some("python".to_string()),
        semantic_profile: Some("python-3.11".to_string()),
    };
    scope.validate().unwrap();
    check_frontend_scope(&scope).unwrap();

    let sent = vec!["model.src".to_string()];
    let report = check_frontend_consumed_files(&sent, &sent, true).unwrap();
    assert!(report.is_complete());
    assert!(validate_frontend_consumed_files(&sent, &["other.src".to_string()]).is_err());
    assert!(check_frontend_consumed_files(&sent, &["other.src".to_string()], false).is_err());

    let backend = TestBackend {
        manifest: manifest(
            "test-confined-backend",
            PluginKind::TargetBackend,
            None,
            Some("test-text"),
        ),
    };
    let generated = backend
        .generate(&TestIr {
            declarations: vec!["User".to_string()],
        })
        .unwrap();
    let confined = validate_backend_output_confined("generated", &generated).unwrap();
    assert_eq!(confined[0].relative_path, "User.txt");
    check_backend_output_confined("generated", &generated).unwrap();
    assert!(validate_backend_output_confined("other", &generated).is_err());
    check_confined_backend(
        &backend,
        &[ConfinedBackendCase {
            name: "confined under generated".to_string(),
            ir: TestIr {
                declarations: vec!["User".to_string()],
            },
            output_directory: "generated".to_string(),
            expected: BackendExpectation::Generated(generated),
        }],
    )
    .unwrap();

    // Escaping and case-colliding declarations are rejected by confinement.
    let escaping = backend
        .generate(&TestIr {
            declarations: vec!["../escape".to_string()],
        })
        .unwrap();
    assert!(validate_backend_output_confined("generated", &escaping).is_err());
    let colliding = backend
        .generate(&TestIr {
            declarations: vec!["User".to_string(), "user".to_string()],
        })
        .unwrap();
    assert!(validate_backend_output_confined("generated", &colliding).is_err());
}
