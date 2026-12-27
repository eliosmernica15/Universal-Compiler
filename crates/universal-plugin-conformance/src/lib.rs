use std::fmt;
use universal_plugin_api::{
    validate_backend_output_confined, validate_frontend_consumed_files, validate_generated_files,
    validate_manifest, BuildProvider, CommandPlan, Dependency, DependencyMapper,
    DependencyResolution, FormatterProvider, FrameworkDetection, FrameworkFrontend,
    FrontendConsumedFiles, FrontendScope, GeneratedFile, LanguageFrontend, PluginError,
    PluginSignature, ProjectSnapshot, StagedFile, TargetBackend, ValidationReport, Validator,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpectedPluginError {
    InvalidInput,
    Unsupported,
    Failed,
}

impl ExpectedPluginError {
    fn matches(self, error: &PluginError) -> bool {
        matches!(
            (self, error),
            (Self::InvalidInput, PluginError::InvalidInput(_))
                | (Self::Unsupported, PluginError::Unsupported(_))
                | (Self::Failed, PluginError::Failed(_))
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrontendExpectation<I> {
    Parsed(I),
    Error(ExpectedPluginError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendCase<I> {
    pub name: String,
    pub project: ProjectSnapshot,
    pub expected: FrontendExpectation<I>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendExpectation {
    Generated(Vec<GeneratedFile>),
    Error(ExpectedPluginError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendCase<I> {
    pub name: String,
    pub ir: I,
    pub expected: BackendExpectation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedOutput<T> {
    Output(T),
    Error(ExpectedPluginError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameworkCase {
    pub name: String,
    pub project: ProjectSnapshot,
    pub expected: ExpectedOutput<Vec<FrameworkDetection>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyCase {
    pub name: String,
    pub source: Dependency,
    pub expected: ExpectedOutput<DependencyResolution>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildProviderCase {
    pub name: String,
    pub project: ProjectSnapshot,
    pub expected: ExpectedOutput<Vec<CommandPlan>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatterProviderCase {
    pub name: String,
    pub generated_paths: Vec<String>,
    pub expected: ExpectedOutput<Vec<CommandPlan>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatorCase {
    pub name: String,
    pub staged: Vec<StagedFile>,
    pub expected: ExpectedOutput<ValidationReport>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConformanceFailure {
    pub case: Option<String>,
    pub message: String,
}

impl fmt::Display for ConformanceFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.case {
            Some(case) => write!(formatter, "{case}: {}", self.message),
            None => formatter.write_str(&self.message),
        }
    }
}

pub fn check_frontend<F>(
    frontend: &F,
    cases: &[FrontendCase<F::Ir>],
) -> Result<(), Vec<ConformanceFailure>>
where
    F: LanguageFrontend,
    F::Ir: PartialEq + fmt::Debug,
{
    if let Err(error) = validate_manifest(frontend.manifest()) {
        return Err(vec![ConformanceFailure {
            case: None,
            message: format!("invalid plugin manifest: {error}"),
        }]);
    }
    if cases.is_empty() {
        return Err(empty_suite_failure());
    }

    let mut failures = Vec::new();
    for case in cases {
        match (&case.expected, frontend.parse(&case.project)) {
            (FrontendExpectation::Parsed(expected), Ok(actual)) if *expected == actual => {}
            (FrontendExpectation::Parsed(expected), Ok(actual)) => {
                failures.push(failure(
                    &case.name,
                    format!("parsed IR did not match; expected {expected:?}, got {actual:?}"),
                ));
            }
            (FrontendExpectation::Parsed(_), Err(error)) => {
                failures.push(failure(&case.name, format!("unexpected error: {error}")));
            }
            (FrontendExpectation::Error(expected), Err(error)) if expected.matches(&error) => {}
            (FrontendExpectation::Error(expected), Err(error)) => failures.push(failure(
                &case.name,
                format!("expected {expected:?}, got error {error}"),
            )),
            (FrontendExpectation::Error(expected), Ok(_)) => failures.push(failure(
                &case.name,
                format!("expected {expected:?} error, but parsing succeeded"),
            )),
        }
    }

    failures.is_empty().then_some(()).ok_or(failures)
}

pub fn check_backend<B, I>(
    backend: &B,
    cases: &[BackendCase<I>],
) -> Result<(), Vec<ConformanceFailure>>
where
    B: TargetBackend<I>,
{
    if let Err(error) = validate_manifest(backend.manifest()) {
        return Err(vec![ConformanceFailure {
            case: None,
            message: format!("invalid plugin manifest: {error}"),
        }]);
    }
    if cases.is_empty() {
        return Err(empty_suite_failure());
    }

    let mut failures = Vec::new();
    for case in cases {
        match (&case.expected, backend.generate(&case.ir)) {
            (BackendExpectation::Generated(expected), Ok(actual)) => {
                if let Err(error) = validate_generated_files(&actual) {
                    failures.push(failure(
                        &case.name,
                        format!("generated files violate the output contract: {error}"),
                    ));
                } else if expected != &actual {
                    failures.push(failure(
                        &case.name,
                        format!(
                            "generated files did not match; expected {expected:?}, got {actual:?}"
                        ),
                    ));
                }
            }
            (BackendExpectation::Error(expected), Err(error)) if expected.matches(&error) => {}
            (BackendExpectation::Error(expected), Err(error)) => failures.push(failure(
                &case.name,
                format!("expected {expected:?}, got error {error}"),
            )),
            (BackendExpectation::Error(expected), Ok(actual)) => {
                let contract_error = validate_generated_files(&actual).err();
                if let Some(error) = contract_error {
                    failures.push(failure(
                        &case.name,
                        format!("expected {expected:?} error, but plugin generated unsafe files: {error}"),
                    ));
                } else {
                    failures.push(failure(
                        &case.name,
                        format!("expected {expected:?} error, but generation succeeded"),
                    ));
                }
            }
            (BackendExpectation::Generated(_), Err(error)) => {
                failures.push(failure(&case.name, format!("unexpected error: {error}")));
            }
        }
    }

    failures.is_empty().then_some(()).ok_or(failures)
}

/// One backend case with a confined `output_directory`: every generated
/// file must lie under that directory (the expected files are the raw paths
/// the plugin returned, including the output directory prefix).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfinedBackendCase<I> {
    pub name: String,
    pub ir: I,
    pub output_directory: String,
    pub expected: BackendExpectation,
}

/// Check a frontend scope object against the scoped-identifier rules. An
/// empty scope (the legacy unscoped dispatch) is valid.
pub fn check_frontend_scope(scope: &FrontendScope) -> Result<(), Vec<ConformanceFailure>> {
    scope.validate().map_err(|error| {
        vec![ConformanceFailure {
            case: None,
            message: format!("invalid frontend scope: {error}"),
        }]
    })
}

/// Validate a `consumed_files` claim against the paths a host sent.
///
/// Unknown, duplicate or escaping claims fail. Sent-but-unconsumed files are
/// reported in the returned report; with `require_complete` they also fail.
pub fn check_frontend_consumed_files(
    sent_paths: &[String],
    consumed: &[String],
    require_complete: bool,
) -> Result<FrontendConsumedFiles, Vec<ConformanceFailure>> {
    let report = validate_frontend_consumed_files(sent_paths, consumed).map_err(|error| {
        vec![ConformanceFailure {
            case: None,
            message: format!("consumed-files claim violates the frontend contract: {error}"),
        }]
    })?;
    if require_complete && !report.is_complete() {
        return Err(vec![ConformanceFailure {
            case: None,
            message: format!(
                "consumed-files claim leaves sent files unconsumed: {:?}",
                report.unconsumed
            ),
        }]);
    }
    Ok(report)
}

/// Validate generated files against one confined output directory, returning
/// them re-rooted relative to it (see
/// [`validate_backend_output_confined`]).
pub fn check_backend_output_confined(
    output_directory: &str,
    files: &[GeneratedFile],
) -> Result<Vec<GeneratedFile>, Vec<ConformanceFailure>> {
    validate_backend_output_confined(output_directory, files).map_err(|error| {
        vec![ConformanceFailure {
            case: None,
            message: format!("generated files violate the confined output contract: {error}"),
        }]
    })
}

/// Like [`check_backend`], but every generated file must additionally stay
/// under the case's `output_directory`.
pub fn check_confined_backend<B, I>(
    backend: &B,
    cases: &[ConfinedBackendCase<I>],
) -> Result<(), Vec<ConformanceFailure>>
where
    B: TargetBackend<I>,
{
    if let Err(error) = validate_manifest(backend.manifest()) {
        return Err(vec![ConformanceFailure {
            case: None,
            message: format!("invalid plugin manifest: {error}"),
        }]);
    }
    if cases.is_empty() {
        return Err(empty_suite_failure());
    }

    let mut failures = Vec::new();
    for case in cases {
        match (&case.expected, backend.generate(&case.ir)) {
            (BackendExpectation::Generated(expected), Ok(actual)) => {
                match validate_backend_output_confined(&case.output_directory, &actual) {
                    Ok(_) if *expected == actual => {}
                    Ok(_) => failures.push(failure(
                        &case.name,
                        format!(
                            "generated files did not match; expected {expected:?}, got {actual:?}"
                        ),
                    )),
                    Err(error) => failures.push(failure(
                        &case.name,
                        format!(
                            "generated files violate the confined output contract: {error}"
                        ),
                    )),
                }
            }
            (BackendExpectation::Error(expected), Err(error)) if expected.matches(&error) => {}
            (BackendExpectation::Error(expected), Err(error)) => failures.push(failure(
                &case.name,
                format!("expected {expected:?}, got error {error}"),
            )),
            (BackendExpectation::Error(expected), Ok(actual)) => {
                match validate_backend_output_confined(&case.output_directory, &actual) {
                    Err(error) => failures.push(failure(
                        &case.name,
                        format!("expected {expected:?} error, but plugin generated unsafe files: {error}"),
                    )),
                    Ok(_) => failures.push(failure(
                        &case.name,
                        format!("expected {expected:?} error, but generation succeeded"),
                    )),
                }
            }
            (BackendExpectation::Generated(_), Err(error)) => {
                failures.push(failure(&case.name, format!("unexpected error: {error}")));
            }
        }
    }

    failures.is_empty().then_some(()).ok_or(failures)
}

pub fn check_framework_frontend<F>(
    frontend: &F,
    cases: &[FrameworkCase],
) -> Result<(), Vec<ConformanceFailure>>
where
    F: FrameworkFrontend,
{
    if let Err(error) = validate_manifest(frontend.manifest()) {
        return Err(manifest_failure(error));
    }
    if cases.is_empty() {
        return Err(empty_suite_failure());
    }

    check_cases(cases.iter().map(|case| {
        (
            case.name.as_str(),
            &case.expected,
            frontend.detect(&case.project),
        )
    }))
}

pub fn check_dependency_mapper<M>(
    mapper: &M,
    cases: &[DependencyCase],
) -> Result<(), Vec<ConformanceFailure>>
where
    M: DependencyMapper,
{
    if let Err(error) = validate_manifest(mapper.manifest()) {
        return Err(manifest_failure(error));
    }
    if cases.is_empty() {
        return Err(empty_suite_failure());
    }

    check_cases(
        cases
            .iter()
            .map(|case| (case.name.as_str(), &case.expected, mapper.map(&case.source))),
    )
}

pub fn check_build_provider<P>(
    provider: &P,
    cases: &[BuildProviderCase],
) -> Result<(), Vec<ConformanceFailure>>
where
    P: BuildProvider,
{
    if let Err(error) = validate_manifest(provider.manifest()) {
        return Err(manifest_failure(error));
    }
    if cases.is_empty() {
        return Err(empty_suite_failure());
    }

    check_command_cases(cases.iter().map(|case| {
        (
            case.name.as_str(),
            &case.expected,
            provider.plan_commands(&case.project),
        )
    }))
}

pub fn check_formatter_provider<P>(
    provider: &P,
    cases: &[FormatterProviderCase],
) -> Result<(), Vec<ConformanceFailure>>
where
    P: FormatterProvider,
{
    if let Err(error) = validate_manifest(provider.manifest()) {
        return Err(manifest_failure(error));
    }
    if cases.is_empty() {
        return Err(empty_suite_failure());
    }

    check_command_cases(cases.iter().map(|case| {
        (
            case.name.as_str(),
            &case.expected,
            provider.plan_format(&case.generated_paths),
        )
    }))
}

pub fn check_validator<V>(
    validator: &V,
    cases: &[ValidatorCase],
) -> Result<(), Vec<ConformanceFailure>>
where
    V: Validator,
{
    if let Err(error) = validate_manifest(validator.manifest()) {
        return Err(manifest_failure(error));
    }
    if cases.is_empty() {
        return Err(empty_suite_failure());
    }

    let mut failures = Vec::new();
    for case in cases {
        let mut staged_paths = Vec::new();
        let mut input_invalid = false;
        for file in &case.staged {
            match file.validate_path() {
                Ok(()) => staged_paths.push(file.path.clone()),
                Err(error) => {
                    failures.push(failure(
                        &case.name,
                        format!("staged fixture path violates the input contract: {error}"),
                    ));
                    input_invalid = true;
                }
            }
        }
        if input_invalid {
            continue;
        }
        match (&case.expected, validator.validate(&case.staged)) {
            (ExpectedOutput::Output(expected), Ok(actual)) => {
                if let Err(error) = actual.validate(&staged_paths) {
                    failures.push(failure(
                        &case.name,
                        format!("validation report violates the output contract: {error}"),
                    ));
                } else if expected != &actual {
                    failures.push(failure(
                        &case.name,
                        format!(
                            "validation report did not match; expected {expected:?}, got {actual:?}"
                        ),
                    ));
                }
            }
            (ExpectedOutput::Output(_), Err(error)) => {
                failures.push(failure(&case.name, format!("unexpected error: {error}")));
            }
            (ExpectedOutput::Error(expected), Err(error)) if expected.matches(&error) => {}
            (ExpectedOutput::Error(expected), Err(error)) => failures.push(failure(
                &case.name,
                format!("expected {expected:?}, got error {error}"),
            )),
            (ExpectedOutput::Error(expected), Ok(actual)) => failures.push(failure(
                &case.name,
                format!("expected {expected:?} error, but plugin returned {actual:?}"),
            )),
        }
    }

    failures.is_empty().then_some(()).ok_or(failures)
}

/// Check a bundle signature against the signing contract and the key ids a
/// trust policy would accept.
///
/// This validates the encoding and the declared key identity only. It has no
/// bundle digest, so it cannot perform the Ed25519 verification that the host
/// runtime performs at install and load time; a passing result is not proof of
/// authenticity.
pub fn check_signature(
    signature: Option<&PluginSignature>,
    trusted_key_ids: &[String],
    require_signature: bool,
) -> Result<(), Vec<ConformanceFailure>> {
    let Some(signature) = signature else {
        return if require_signature {
            Err(vec![ConformanceFailure {
                case: None,
                message: "the trust policy requires a signature but the manifest has none"
                    .to_string(),
            }])
        } else {
            Ok(())
        };
    };
    if let Err(error) = signature.validate_format() {
        return Err(vec![ConformanceFailure {
            case: None,
            message: format!("invalid plugin signature: {error}"),
        }]);
    }
    if !trusted_key_ids.is_empty()
        && !trusted_key_ids
            .iter()
            .any(|key_id| key_id == &signature.key_id)
    {
        return Err(vec![ConformanceFailure {
            case: None,
            message: format!(
                "plugin is signed by key `{}` which is not in the trusted key list",
                signature.key_id
            ),
        }]);
    }
    Ok(())
}

fn check_cases<'a, T: PartialEq + fmt::Debug + 'a>(
    cases: impl IntoIterator<Item = (&'a str, &'a ExpectedOutput<T>, Result<T, PluginError>)>,
) -> Result<(), Vec<ConformanceFailure>> {
    let failures = cases
        .into_iter()
        .filter_map(|(name, expected, actual)| compare_case(name, expected, actual))
        .collect::<Vec<_>>();
    failures.is_empty().then_some(()).ok_or(failures)
}

fn check_command_cases<'a>(
    cases: impl IntoIterator<
        Item = (
            &'a str,
            &'a ExpectedOutput<Vec<CommandPlan>>,
            Result<Vec<CommandPlan>, PluginError>,
        ),
    >,
) -> Result<(), Vec<ConformanceFailure>> {
    let failures = cases
        .into_iter()
        .filter_map(|(name, expected, actual)| {
            if let Ok(commands) = &actual {
                for command in commands {
                    if let Err(error) = command.validate() {
                        return Some(failure(
                            name,
                            format!("command plan violates the output contract: {error}"),
                        ));
                    }
                }
            }
            compare_case(name, expected, actual)
        })
        .collect::<Vec<_>>();
    failures.is_empty().then_some(()).ok_or(failures)
}

fn compare_case<T: PartialEq + fmt::Debug>(
    name: &str,
    expected: &ExpectedOutput<T>,
    actual: Result<T, PluginError>,
) -> Option<ConformanceFailure> {
    match (expected, actual) {
        (ExpectedOutput::Output(expected), Ok(actual)) if *expected == actual => None,
        (ExpectedOutput::Output(expected), Ok(actual)) => Some(failure(
            name,
            format!("output did not match; expected {expected:?}, got {actual:?}"),
        )),
        (ExpectedOutput::Output(_), Err(error)) => {
            Some(failure(name, format!("unexpected error: {error}")))
        }
        (ExpectedOutput::Error(expected), Err(error)) if expected.matches(&error) => None,
        (ExpectedOutput::Error(expected), Err(error)) => Some(failure(
            name,
            format!("expected {expected:?}, got error {error}"),
        )),
        (ExpectedOutput::Error(expected), Ok(_)) => Some(failure(
            name,
            format!("expected {expected:?} error, but plugin returned output"),
        )),
    }
}

fn manifest_failure(error: PluginError) -> Vec<ConformanceFailure> {
    vec![ConformanceFailure {
        case: None,
        message: format!("invalid plugin manifest: {error}"),
    }]
}

fn empty_suite_failure() -> Vec<ConformanceFailure> {
    vec![ConformanceFailure {
        case: None,
        message: "conformance suite must include at least one fixture case".to_string(),
    }]
}

fn failure(case: &str, message: String) -> ConformanceFailure {
    ConformanceFailure {
        case: Some(case.to_string()),
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use universal_plugin_api::{
        Plugin, PluginKind, PluginManifest, PluginSignature, PluginTrust, SourceFile,
        ValidationDiagnostic, ValidationSeverity, ValidationStatus, PLUGIN_API_VERSION,
        PLUGIN_SIGNATURE_ALGORITHM,
    };

    fn manifest(id: &str, kind: PluginKind) -> PluginManifest {
        PluginManifest {
            id: id.to_string(),
            version: "0.1.0".to_string(),
            api_version: PLUGIN_API_VERSION,
            kind,
            source: matches!(
                kind,
                PluginKind::LanguageFrontend
                    | PluginKind::FrameworkFrontend
                    | PluginKind::DependencyMapper
            )
            .then(|| "fixture-source".to_string()),
            target: matches!(
                kind,
                PluginKind::TargetBackend | PluginKind::DependencyMapper
            )
            .then(|| "fixture-target".to_string()),
            language_or_framework_versions: vec!["test-1".to_string()],
            capabilities: vec!["test-conformance".to_string()],
            license: "MIT".to_string(),
            trust: PluginTrust::ThirdParty,
            dependencies: Vec::new(),
            toolchain_requirements: Vec::new(),
            conformance_suite: vec!["conformance-unit-test".to_string()],
        }
    }

    fn snapshot(files: usize) -> ProjectSnapshot {
        ProjectSnapshot {
            files: (0..files)
                .map(|index| SourceFile {
                    path: format!("src/file{index}.txt"),
                    contents: "fixture".to_string(),
                })
                .collect(),
        }
    }

    struct CountingFrontend {
        manifest: PluginManifest,
    }

    impl Plugin for CountingFrontend {
        fn manifest(&self) -> &PluginManifest {
            &self.manifest
        }
    }

    impl LanguageFrontend for CountingFrontend {
        type Ir = usize;

        fn parse(&self, project: &ProjectSnapshot) -> Result<usize, PluginError> {
            if project.files.is_empty() {
                return Err(PluginError::InvalidInput("no files".to_string()));
            }
            Ok(project.files.len())
        }
    }

    struct TextBackend {
        manifest: PluginManifest,
        path: &'static str,
    }

    impl Plugin for TextBackend {
        fn manifest(&self) -> &PluginManifest {
            &self.manifest
        }
    }

    impl TargetBackend<usize> for TextBackend {
        fn generate(&self, ir: &usize) -> Result<Vec<GeneratedFile>, PluginError> {
            Ok(vec![GeneratedFile {
                relative_path: format!("{}/{ir}.txt", self.path),
                contents: "generated".to_string(),
            }])
        }
    }

    struct PathCheckingValidator {
        manifest: PluginManifest,
        reported_path: &'static str,
    }

    impl Plugin for PathCheckingValidator {
        fn manifest(&self) -> &PluginManifest {
            &self.manifest
        }
    }

    impl Validator for PathCheckingValidator {
        fn validate(&self, staged: &[StagedFile]) -> Result<ValidationReport, PluginError> {
            let _ = staged;
            Ok(ValidationReport {
                status: ValidationStatus::Passed,
                diagnostics: vec![ValidationDiagnostic {
                    severity: ValidationSeverity::Warning,
                    code: "fixture".to_string(),
                    path: self.reported_path.to_string(),
                    line: Some(1),
                    column: Some(1),
                    message: "fixture diagnostic".to_string(),
                    blocks_publication: false,
                }],
            })
        }
    }

    struct FixedBuildProvider {
        manifest: PluginManifest,
        working_directory: &'static str,
    }

    impl Plugin for FixedBuildProvider {
        fn manifest(&self) -> &PluginManifest {
            &self.manifest
        }
    }

    impl BuildProvider for FixedBuildProvider {
        fn plan_commands(
            &self,
            project: &ProjectSnapshot,
        ) -> Result<Vec<CommandPlan>, PluginError> {
            let _ = project;
            Ok(vec![CommandPlan {
                purpose: universal_plugin_api::CommandPurpose::Build,
                executable: "cargo".to_string(),
                arguments: vec!["build".to_string()],
                working_directory: self.working_directory.to_string(),
            }])
        }
    }

    #[test]
    fn frontend_cases_accept_matching_ir_and_report_mismatches_and_empty_suites() {
        let frontend = CountingFrontend {
            manifest: manifest("counting-frontend", PluginKind::LanguageFrontend),
        };
        let cases = vec![
            FrontendCase {
                name: "two files".to_string(),
                project: snapshot(2),
                expected: FrontendExpectation::Parsed(2),
            },
            FrontendCase {
                name: "empty input".to_string(),
                project: snapshot(0),
                expected: FrontendExpectation::Error(ExpectedPluginError::InvalidInput),
            },
        ];
        assert_eq!(check_frontend(&frontend, &cases), Ok(()));

        let mismatched = vec![FrontendCase {
            name: "wrong count".to_string(),
            project: snapshot(2),
            expected: FrontendExpectation::Parsed(3),
        }];
        let failures = check_frontend(&frontend, &mismatched).unwrap_err();
        assert_eq!(failures[0].case.as_deref(), Some("wrong count"));
        assert!(failures[0].message.contains("did not match"));

        let empty = check_frontend(&frontend, &[]).unwrap_err();
        assert!(empty[0].message.contains("at least one fixture case"));
    }

    #[test]
    fn backend_cases_enforce_the_generated_output_contract() {
        let safe = TextBackend {
            manifest: manifest("text-backend", PluginKind::TargetBackend),
            path: "generated",
        };
        let expected = vec![GeneratedFile {
            relative_path: "generated/2.txt".to_string(),
            contents: "generated".to_string(),
        }];
        let cases = vec![BackendCase {
            name: "two modules".to_string(),
            ir: 2usize,
            expected: BackendExpectation::Generated(expected),
        }];
        assert_eq!(check_backend(&safe, &cases), Ok(()));

        let unsafe_backend = TextBackend {
            manifest: manifest("unsafe-backend", PluginKind::TargetBackend),
            path: "../escape",
        };
        let failures = check_backend(&unsafe_backend, &cases).unwrap_err();
        assert!(failures[0].message.contains("output contract"));
    }

    #[test]
    fn validator_cases_reject_reports_that_spoof_staged_paths() {
        let honest = PathCheckingValidator {
            manifest: manifest("honest-validator", PluginKind::Validator),
            reported_path: "out/model.py",
        };
        let staged = vec![StagedFile {
            path: "out/model.py".to_string(),
            contents: "x = 1\n".to_string(),
        }];
        let expected = ValidationReport {
            status: ValidationStatus::Passed,
            diagnostics: vec![ValidationDiagnostic {
                severity: ValidationSeverity::Warning,
                code: "fixture".to_string(),
                path: "out/model.py".to_string(),
                line: Some(1),
                column: Some(1),
                message: "fixture diagnostic".to_string(),
                blocks_publication: false,
            }],
        };
        let cases = vec![ValidatorCase {
            name: "honest".to_string(),
            staged: staged.clone(),
            expected: ExpectedOutput::Output(expected),
        }];
        assert_eq!(check_validator(&honest, &cases), Ok(()));

        let spoofed = PathCheckingValidator {
            manifest: manifest("spoofed-validator", PluginKind::Validator),
            reported_path: "../outside.py",
        };
        let failures = check_validator(&spoofed, &cases).unwrap_err();
        assert!(failures[0].message.contains("output contract"));
    }

    #[test]
    fn signature_cases_check_encoding_and_key_identity_but_not_authenticity() {
        let key_id = "a".repeat(64);
        let signature = PluginSignature {
            algorithm: PLUGIN_SIGNATURE_ALGORITHM.to_string(),
            key_id: key_id.clone(),
            public_key: "b".repeat(64),
            signature: "c".repeat(128),
        };
        assert_eq!(check_signature(None, &[], false), Ok(()));
        assert!(check_signature(None, &[], true).is_err());
        assert_eq!(
            check_signature(Some(&signature), std::slice::from_ref(&key_id), true),
            Ok(())
        );
        let error = check_signature(Some(&signature), &["d".repeat(64)], false).unwrap_err();
        assert!(error[0].message.contains("not in the trusted key list"));

        let mut malformed = signature.clone();
        malformed.signature = "not-hex".to_string();
        let error = check_signature(Some(&malformed), &[], false).unwrap_err();
        assert!(error[0].message.contains("invalid plugin signature"));
    }

    #[test]
    fn provider_command_plans_are_validated_as_data_and_never_executed() {
        let valid = FixedBuildProvider {
            manifest: manifest("build-provider", PluginKind::BuildProvider),
            working_directory: ".",
        };
        let plan = vec![CommandPlan {
            purpose: universal_plugin_api::CommandPurpose::Build,
            executable: "cargo".to_string(),
            arguments: vec!["build".to_string()],
            working_directory: ".".to_string(),
        }];
        let cases = vec![BuildProviderCase {
            name: "valid plan".to_string(),
            project: snapshot(1),
            expected: ExpectedOutput::Output(plan),
        }];
        assert_eq!(check_build_provider(&valid, &cases), Ok(()));

        let escaping = FixedBuildProvider {
            manifest: manifest("escaping-provider", PluginKind::BuildProvider),
            working_directory: "../outside",
        };
        let failures = check_build_provider(&escaping, &cases).unwrap_err();
        assert!(failures[0].message.contains("output contract"));
    }

    #[test]
    fn scoped_frontend_and_confined_backend_cases_enforce_the_new_contracts() {
        let scope = FrontendScope {
            component_id: Some("payments".to_string()),
            group_id: Some("payments-python".to_string()),
            language_id: Some("python".to_string()),
            semantic_profile: Some("python-3.11".to_string()),
        };
        assert_eq!(check_frontend_scope(&scope), Ok(()));
        assert_eq!(check_frontend_scope(&FrontendScope::default()), Ok(()));
        let invalid = FrontendScope {
            language_id: Some("has space".to_string()),
            ..FrontendScope::default()
        };
        let failures = check_frontend_scope(&invalid).unwrap_err();
        assert!(failures[0].message.contains("invalid frontend scope"));

        let sent = vec!["src/a.py".to_string(), "src/b.py".to_string()];
        let report = check_frontend_consumed_files(
            &sent,
            &["src/b.py".to_string(), "src/a.py".to_string()],
            true,
        )
        .unwrap();
        assert!(report.is_complete());

        // Partial consumption is reported; requiring completeness fails.
        let partial =
            check_frontend_consumed_files(&sent, &["src/a.py".to_string()], false).unwrap();
        assert_eq!(partial.unconsumed, vec!["src/b.py".to_string()]);
        let failures =
            check_frontend_consumed_files(&sent, &["src/a.py".to_string()], true).unwrap_err();
        assert!(failures[0].message.contains("unconsumed"));

        // Claiming a file that was never sent fails the contract.
        let failures = check_frontend_consumed_files(
            &sent,
            &["src/a.py".to_string(), "src/never-sent.py".to_string()],
            false,
        )
        .unwrap_err();
        assert!(failures[0].message.contains("frontend contract"));

        let backend = TextBackend {
            manifest: manifest("confined-backend", PluginKind::TargetBackend),
            path: "generated",
        };
        let expected = vec![GeneratedFile {
            relative_path: "generated/2.txt".to_string(),
            contents: "generated".to_string(),
        }];
        let confined = vec![ConfinedBackendCase {
            name: "under generated".to_string(),
            ir: 2usize,
            output_directory: "generated".to_string(),
            expected: BackendExpectation::Generated(expected.clone()),
        }];
        assert_eq!(check_confined_backend(&backend, &confined), Ok(()));
        assert!(check_confined_backend(&backend, &[]).is_err());

        // The same output under a different output directory is an escape.
        let wrong_directory = vec![ConfinedBackendCase {
            output_directory: "other".to_string(),
            ..confined[0].clone()
        }];
        let failures = check_confined_backend(&backend, &wrong_directory).unwrap_err();
        assert!(failures[0].message.contains("confined output contract"));

        // The standalone checker returns re-rooted files and rejects
        // case-colliding outputs inside the directory.
        let confined_files = check_backend_output_confined("generated", &expected).unwrap();
        assert_eq!(confined_files[0].relative_path, "2.txt");
        let colliding = vec![
            GeneratedFile {
                relative_path: "generated/Models.txt".to_string(),
                contents: "first".to_string(),
            },
            GeneratedFile {
                relative_path: "generated/models.txt".to_string(),
                contents: "second".to_string(),
            },
        ];
        assert!(check_backend_output_confined("generated", &colliding).is_err());
    }
}
