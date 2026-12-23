use std::fmt;
use universal_plugin_api::{
    validate_generated_files, validate_manifest, BuildProvider, CommandPlan, Dependency,
    DependencyMapper, DependencyResolution, FormatterProvider, FrameworkDetection,
    FrameworkFrontend, GeneratedFile, LanguageFrontend, PluginError, ProjectSnapshot, StagedFile,
    TargetBackend, ValidationReport, Validator,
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
