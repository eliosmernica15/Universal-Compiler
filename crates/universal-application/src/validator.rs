//! Validator plugin contract and host-controlled publication policy.
//!
//! Validators receive bounded, read-only staged file contents over the plugin
//! protocol. They never receive a writable output path. Their findings are
//! untrusted input: the host validates paths, codes, severities and bounds, and
//! the host alone decides whether publication may proceed. A plugin cannot
//! downgrade an error-severity finding by clearing `blocks_publication`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use universal_core::{Diagnostic, Severity};

use crate::ApplicationError;

pub const VALIDATOR_PROTOCOL_VERSION: u32 = 1;
pub const MAX_VALIDATOR_FILES: usize = 512;
pub const MAX_VALIDATOR_FILE_BYTES: usize = 1024 * 1024;
pub const MAX_VALIDATOR_TOTAL_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_VALIDATOR_DIAGNOSTICS: usize = 256;
pub const MAX_VALIDATOR_MESSAGE_CHARS: usize = 2048;
pub const MAX_VALIDATOR_CODE_CHARS: usize = 128;

/// One read-only staged file sent to a validator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ValidatorFile {
    pub path: String,
    pub contents: String,
}

/// Versioned validator request. Paths are staged-output-relative and the
/// contents are bounded by the host before this request is constructed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ValidatorRequest {
    pub protocol_version: u32,
    pub target: String,
    pub files: Vec<ValidatorFile>,
}

/// External validator invoked after generation and before publication.
pub trait ExternalValidator {
    fn id(&self) -> &str;
    fn version(&self) -> &str;
    fn validate(&self, request: &ValidatorRequest) -> Result<serde_json::Value, String>;
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidatorResponse {
    protocol_version: u32,
    plugin: ValidatorIdentity,
    status: String,
    #[serde(default)]
    diagnostics: Vec<ValidatorDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidatorIdentity {
    id: String,
    version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidatorDiagnostic {
    severity: String,
    code: String,
    path: String,
    #[serde(default)]
    line: Option<u64>,
    #[serde(default)]
    column: Option<u64>,
    message: String,
    #[serde(default)]
    blocks_publication: bool,
}

/// One accepted validator finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatorFinding {
    pub severity: String,
    pub code: String,
    pub path: String,
    pub line: Option<u64>,
    pub column: Option<u64>,
    pub message: String,
    pub blocks_publication: bool,
}

impl ValidatorFinding {
    pub fn as_diagnostic(&self) -> Diagnostic {
        Diagnostic {
            code: self.code.clone(),
            severity: match self.severity.as_str() {
                "error" => Severity::Error,
                "warning" => Severity::Warning,
                _ => Severity::Info,
            },
            stage: "validation".to_string(),
            message: format!("{}:{}: {}", self.path, self.line.unwrap_or(0), self.message),
            remediation: None,
        }
    }
}

/// Accepted validator result. `blocks_publication` is computed by the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatorReport {
    pub validator: String,
    pub status: String,
    pub findings: Vec<ValidatorFinding>,
    pub blocks_publication: bool,
}

impl ValidatorReport {
    pub fn blocking_findings(&self) -> Vec<&ValidatorFinding> {
        self.findings
            .iter()
            .filter(|finding| finding.blocks_publication)
            .collect()
    }
}

fn validate_code(value: &str) -> Result<(), ApplicationError> {
    if value.is_empty()
        || value.len() > MAX_VALIDATOR_CODE_CHARS
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(ApplicationError::Unsupported(format!(
            "validator returned an invalid diagnostic code: {value:?}"
        )));
    }
    Ok(())
}

fn validate_message(value: &str) -> Result<(), ApplicationError> {
    if value.trim().is_empty()
        || value.chars().count() > MAX_VALIDATOR_MESSAGE_CHARS
        || value.chars().any(char::is_control)
    {
        return Err(ApplicationError::Unsupported(
            "validator returned an empty, oversized or unsafe diagnostic message".to_string(),
        ));
    }
    Ok(())
}

fn validate_staged_path(path: &str, staged: &BTreeSet<String>) -> Result<(), ApplicationError> {
    let unsafe_path = path.is_empty()
        || path.starts_with(['/', '\\'])
        || path.contains(':')
        || path.contains('\0')
        || path
            .split(['/', '\\'])
            .any(|part| part.is_empty() || part == "." || part == "..");
    if unsafe_path || !staged.contains(path) {
        return Err(ApplicationError::UnsafeOutput(format!(
            "validator referenced a path outside the staged output: {path:?}"
        )));
    }
    Ok(())
}

/// Validate a raw validator response against the bounded staged file set.
pub fn validate_validator_response(
    value: &serde_json::Value,
    staged_paths: &BTreeSet<String>,
    validator_id: &str,
    validator_version: &str,
) -> Result<ValidatorReport, ApplicationError> {
    let response: ValidatorResponse = serde_json::from_value(value.clone()).map_err(|error| {
        ApplicationError::Unsupported(format!("validator returned a malformed response: {error}"))
    })?;
    if response.protocol_version != VALIDATOR_PROTOCOL_VERSION {
        return Err(ApplicationError::Unsupported(format!(
            "validator protocol version {} is not supported (expected {VALIDATOR_PROTOCOL_VERSION})",
            response.protocol_version
        )));
    }
    if response.plugin.id.is_empty()
        || response.plugin.id.len() > 128
        || response.plugin.id.chars().any(char::is_control)
        || response.plugin.version.is_empty()
        || response.plugin.version.len() > 128
        || response.plugin.version.chars().any(char::is_control)
    {
        return Err(ApplicationError::Unsupported(
            "validator returned an invalid plugin identity".to_string(),
        ));
    }
    if !matches!(response.status.as_str(), "passed" | "failed") {
        return Err(ApplicationError::Unsupported(format!(
            "validator returned an unknown status `{}`",
            response.status
        )));
    }
    if response.diagnostics.len() > MAX_VALIDATOR_DIAGNOSTICS {
        return Err(ApplicationError::Unsupported(format!(
            "validator returned more than {MAX_VALIDATOR_DIAGNOSTICS} diagnostics"
        )));
    }

    let mut findings = Vec::with_capacity(response.diagnostics.len());
    for diagnostic in response.diagnostics {
        if !matches!(diagnostic.severity.as_str(), "error" | "warning" | "info") {
            return Err(ApplicationError::Unsupported(format!(
                "validator returned an unknown severity `{}`",
                diagnostic.severity
            )));
        }
        validate_code(&diagnostic.code)?;
        validate_message(&diagnostic.message)?;
        validate_staged_path(&diagnostic.path, staged_paths)?;
        if diagnostic.line == Some(0) || diagnostic.column == Some(0) {
            return Err(ApplicationError::Unsupported(
                "validator returned a zero line or column".to_string(),
            ));
        }
        // Publication policy: error severity and explicit blocking always
        // block, regardless of what the plugin claims in blocks_publication.
        let blocks_publication = diagnostic.blocks_publication || diagnostic.severity == "error";
        findings.push(ValidatorFinding {
            severity: diagnostic.severity,
            code: diagnostic.code,
            path: diagnostic.path,
            line: diagnostic.line,
            column: diagnostic.column,
            message: diagnostic.message,
            blocks_publication,
        });
    }
    findings.sort_by(|left, right| {
        (&left.path, left.line, left.column, &left.code).cmp(&(
            &right.path,
            right.line,
            right.column,
            &right.code,
        ))
    });
    let blocks_publication =
        response.status == "failed" || findings.iter().any(|finding| finding.blocks_publication);
    Ok(ValidatorReport {
        validator: format!("{validator_id}@{validator_version}"),
        status: response.status,
        findings,
        blocks_publication,
    })
}

/// Run a validator over bounded staged files and apply host publication policy.
pub fn run_staged_validation(
    validator: &dyn ExternalValidator,
    target: &str,
    staged: &[(String, Vec<u8>)],
) -> Result<ValidatorReport, ApplicationError> {
    if staged.len() > MAX_VALIDATOR_FILES {
        return Err(ApplicationError::Unsupported(format!(
            "staged output has more than {MAX_VALIDATOR_FILES} files; validation is bounded"
        )));
    }
    let mut total_bytes = 0usize;
    let mut files = Vec::with_capacity(staged.len());
    for (path, contents) in staged {
        if contents.len() > MAX_VALIDATOR_FILE_BYTES {
            return Err(ApplicationError::Unsupported(format!(
                "staged file `{path}` exceeds the {MAX_VALIDATOR_FILE_BYTES}-byte validator limit"
            )));
        }
        total_bytes = total_bytes.saturating_add(contents.len());
        if total_bytes > MAX_VALIDATOR_TOTAL_BYTES {
            return Err(ApplicationError::Unsupported(format!(
                "staged output exceeds the {MAX_VALIDATOR_TOTAL_BYTES}-byte validator limit"
            )));
        }
        let contents = String::from_utf8(contents.clone()).map_err(|_| {
            ApplicationError::Unsupported(format!(
                "staged file `{path}` is not UTF-8 and cannot be validated"
            ))
        })?;
        files.push(ValidatorFile {
            path: path.clone(),
            contents,
        });
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    let request = ValidatorRequest {
        protocol_version: VALIDATOR_PROTOCOL_VERSION,
        target: target.to_string(),
        files,
    };
    let raw = validator
        .validate(&request)
        .map_err(ApplicationError::Unsupported)?;
    let staged_paths = staged
        .iter()
        .map(|(path, _)| path.clone())
        .collect::<BTreeSet<_>>();
    validate_validator_response(&raw, &staged_paths, validator.id(), validator.version())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn staged() -> BTreeSet<String> {
        ["backend/models.py", "universal.manifest.json"]
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    fn diagnostic(severity: &str, code: &str, path: &str, blocks: bool) -> serde_json::Value {
        serde_json::json!({
            "severity": severity,
            "code": code,
            "path": path,
            "line": 1,
            "column": 2,
            "message": "fixture finding",
            "blocks_publication": blocks
        })
    }

    fn response(status: &str, diagnostics: Vec<serde_json::Value>) -> serde_json::Value {
        serde_json::json!({
            "protocol_version": 1,
            "plugin": {"id": "fixture-validator", "version": "0.1.0"},
            "status": status,
            "diagnostics": diagnostics
        })
    }

    fn check(value: &serde_json::Value) -> Result<ValidatorReport, ApplicationError> {
        validate_validator_response(value, &staged(), "fixture-validator", "0.1.0")
    }

    #[test]
    fn warnings_are_accepted_without_blocking_publication() {
        let report = check(&response(
            "passed",
            vec![diagnostic(
                "warning",
                "fixture-warning",
                "backend/models.py",
                false,
            )],
        ))
        .unwrap();
        assert!(!report.blocks_publication);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].severity, "warning");
        assert_eq!(report.validator, "fixture-validator@0.1.0");
    }

    #[test]
    fn errors_block_even_when_the_plugin_clears_the_blocking_flag() {
        let report = check(&response(
            "passed",
            vec![diagnostic(
                "error",
                "fixture-error",
                "backend/models.py",
                false,
            )],
        ))
        .unwrap();
        assert!(report.findings[0].blocks_publication);
        assert!(report.blocks_publication);
    }

    #[test]
    fn explicit_blocking_or_failed_status_blocks_publication() {
        let warning = check(&response(
            "passed",
            vec![diagnostic(
                "warning",
                "fixture-warning",
                "backend/models.py",
                true,
            )],
        ))
        .unwrap();
        assert!(warning.blocks_publication);

        let failed = check(&response("failed", Vec::new())).unwrap();
        assert!(failed.blocks_publication);
    }

    #[test]
    fn rejects_paths_outside_the_staged_output() {
        for path in [
            "../escape.txt",
            "/absolute.txt",
            "C:/windows.txt",
            "not-generated.txt",
        ] {
            let error = check(&response(
                "failed",
                vec![diagnostic("error", "fixture-error", path, true)],
            ))
            .unwrap_err();
            assert!(
                matches!(error, ApplicationError::UnsafeOutput(_)),
                "{path}: {error}"
            );
        }
    }

    #[test]
    fn rejects_malformed_protocol_and_unknown_vocabulary() {
        let mut wrong = response("passed", Vec::new());
        wrong["protocol_version"] = serde_json::json!(7);
        assert!(check(&wrong).is_err());

        let unknown_status = response("maybe", Vec::new());
        assert!(check(&unknown_status).is_err());

        let unknown_severity = response(
            "passed",
            vec![diagnostic("fatal", "fixture", "backend/models.py", false)],
        );
        assert!(check(&unknown_severity).is_err());

        let bad_code = response(
            "passed",
            vec![diagnostic(
                "warning",
                "bad code!",
                "backend/models.py",
                false,
            )],
        );
        assert!(check(&bad_code).is_err());

        let zero_line = serde_json::json!({
            "protocol_version": 1,
            "plugin": {"id": "fixture-validator", "version": "0.1.0"},
            "status": "passed",
            "diagnostics": [{
                "severity": "warning",
                "code": "fixture",
                "path": "backend/models.py",
                "line": 0,
                "message": "zero line"
            }]
        });
        assert!(check(&zero_line).is_err());
    }

    #[test]
    fn rejects_more_diagnostics_than_the_host_bound() {
        let diagnostics = (0..=MAX_VALIDATOR_DIAGNOSTICS)
            .map(|index| {
                diagnostic(
                    "warning",
                    &format!("fixture-{index}"),
                    "backend/models.py",
                    false,
                )
            })
            .collect();
        assert!(check(&response("passed", diagnostics)).is_err());
    }

    #[test]
    fn findings_are_sorted_deterministically() {
        let report = check(&response(
            "passed",
            vec![
                diagnostic("warning", "z-code", "universal.manifest.json", false),
                diagnostic("warning", "a-code", "backend/models.py", false),
            ],
        ))
        .unwrap();
        assert_eq!(report.findings[0].path, "backend/models.py");
        assert_eq!(report.findings[1].path, "universal.manifest.json");
    }

    struct CapturingValidator {
        seen: Mutex<Option<ValidatorRequest>>,
    }

    impl ExternalValidator for CapturingValidator {
        fn id(&self) -> &str {
            "fixture-validator"
        }
        fn version(&self) -> &str {
            "0.1.0"
        }
        fn validate(&self, request: &ValidatorRequest) -> Result<serde_json::Value, String> {
            *self.seen.lock().unwrap() = Some(request.clone());
            Ok(response("passed", Vec::new()))
        }
    }

    #[test]
    fn staged_files_are_sent_read_only_and_bounded() {
        let validator = CapturingValidator {
            seen: Mutex::new(None),
        };
        let report = run_staged_validation(
            &validator,
            "python-dataclasses",
            &[(
                "backend/models.py".to_string(),
                b"class User: pass\n".to_vec(),
            )],
        )
        .unwrap();
        assert!(!report.blocks_publication);
        let seen = validator.seen.lock().unwrap().clone().unwrap();
        assert_eq!(seen.target, "python-dataclasses");
        assert_eq!(seen.files[0].path, "backend/models.py");
        assert_eq!(seen.files[0].contents, "class User: pass\n");

        let oversized = vec![b'x'; MAX_VALIDATOR_FILE_BYTES + 1];
        let error = run_staged_validation(
            &validator,
            "python-dataclasses",
            &[("backend/models.py".to_string(), oversized)],
        )
        .unwrap_err();
        assert!(error.to_string().contains("exceeds"), "{error}");

        let invalid_utf8 = run_staged_validation(
            &validator,
            "python-dataclasses",
            &[("backend/models.py".to_string(), vec![0xff, 0xfe])],
        )
        .unwrap_err();
        assert!(invalid_utf8.to_string().contains("UTF-8"), "{invalid_utf8}");
    }
}
