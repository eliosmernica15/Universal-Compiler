use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use universal_core::{ArchitectureSpec, TargetSpec};

#[derive(Debug)]
pub enum SpecError {
    Parse(String),
    Io(std::io::Error),
    Validation(String),
}

impl std::fmt::Display for SpecError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse(error) => write!(formatter, "TOML parse error: {error}"),
            Self::Io(error) => write!(formatter, "I/O error: {error}"),
            Self::Validation(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for SpecError {}

impl From<toml::de::Error> for SpecError {
    fn from(error: toml::de::Error) -> Self {
        Self::Parse(error.to_string())
    }
}

impl From<std::io::Error> for SpecError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

fn table<'a>(
    value: &'a toml::Value,
    name: &str,
) -> Result<&'a toml::map::Map<String, toml::Value>, SpecError> {
    value
        .as_table()
        .ok_or_else(|| SpecError::Validation(format!("{name} must be a TOML table")))
}

fn check_keys(
    values: &toml::map::Map<String, toml::Value>,
    allowed: &[&str],
    path: &str,
) -> Result<(), SpecError> {
    if let Some(key) = values.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(SpecError::Validation(format!(
            "unknown field `{path}.{key}`"
        )));
    }
    Ok(())
}

fn required_string(
    values: &toml::map::Map<String, toml::Value>,
    key: &str,
    path: &str,
) -> Result<String, SpecError> {
    values
        .get(key)
        .and_then(toml::Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| SpecError::Validation(format!("{path}.{key} must be a string")))
}

fn optional_string(
    values: &toml::map::Map<String, toml::Value>,
    key: &str,
    path: &str,
) -> Result<Option<String>, SpecError> {
    match values.get(key) {
        None => Ok(None),
        Some(value) => value
            .as_str()
            .map(|value| Some(value.to_string()))
            .ok_or_else(|| SpecError::Validation(format!("{path}.{key} must be a string"))),
    }
}

pub fn validate_and_parse(text: &str) -> Result<ArchitectureSpec, SpecError> {
    if text.len() > 1024 * 1024 {
        return Err(SpecError::Validation(
            "specification exceeds the 1 MiB size limit".to_string(),
        ));
    }
    let value: toml::Value = toml::from_str(text)?;
    let root = table(&value, "specification")?;
    check_keys(
        root,
        &["schema_version", "project", "targets", "output"],
        "root",
    )?;
    if root.get("schema_version").and_then(toml::Value::as_integer) != Some(1) {
        return Err(SpecError::Validation(
            "schema_version must be 1".to_string(),
        ));
    }

    let project = table(
        root.get("project")
            .ok_or_else(|| SpecError::Validation("project is required".to_string()))?,
        "project",
    )?;
    check_keys(project, &["name", "mode"], "project")?;
    let project_name = required_string(project, "name", "project")?;
    if project_name.trim().is_empty() {
        return Err(SpecError::Validation(
            "project.name must not be empty".to_string(),
        ));
    }
    if project_name.chars().count() > 128 || project_name.chars().any(char::is_control) {
        return Err(SpecError::Validation(
            "project.name must be at most 128 characters and contain no control characters"
                .to_string(),
        ));
    }
    let mode = required_string(project, "mode", "project")?;
    if !matches!(mode.as_str(), "scaffold" | "convert" | "re-architect") {
        return Err(SpecError::Validation(
            "project.mode must be scaffold, convert, or re-architect".to_string(),
        ));
    }

    let targets_table = table(
        root.get("targets")
            .ok_or_else(|| SpecError::Validation("targets is required".to_string()))?,
        "targets",
    )?;
    if targets_table.is_empty() {
        return Err(SpecError::Validation(
            "at least one target is required".to_string(),
        ));
    }
    let valid_roles = [
        "frontend",
        "backend",
        "shared",
        "database",
        "mobile",
        "desktop",
        "deployment",
    ];
    let mut targets = BTreeMap::new();
    for (role, value) in targets_table {
        if !valid_roles.contains(&role.as_str()) {
            return Err(SpecError::Validation(format!(
                "unknown target role `{role}`"
            )));
        }
        let target_path = format!("targets.{role}");
        let target = table(value, &target_path)?;
        check_keys(target, &["language", "framework", "platform"], &target_path)?;
        let language = required_string(target, "language", &target_path)?;
        if language.trim().is_empty() {
            return Err(SpecError::Validation(format!(
                "{target_path}.language must not be empty"
            )));
        }
        targets.insert(
            role.clone(),
            TargetSpec {
                language,
                framework: optional_string(target, "framework", &target_path)?,
                platform: optional_string(target, "platform", &target_path)?,
            },
        );
    }

    let output = table(
        root.get("output")
            .ok_or_else(|| SpecError::Validation("output is required".to_string()))?,
        "output",
    )?;
    check_keys(output, &["strategy"], "output")?;
    let output_strategy = required_string(output, "strategy", "output")?;
    if !matches!(
        output_strategy.as_str(),
        "new-directory" | "separate-destination"
    ) {
        return Err(SpecError::Validation(
            "output.strategy must be new-directory or separate-destination".to_string(),
        ));
    }

    Ok(ArchitectureSpec {
        schema_version: 1,
        project_name,
        mode,
        targets,
        output_strategy,
    })
}

pub fn read_spec(path: &Path) -> Result<ArchitectureSpec, SpecError> {
    let metadata = fs::metadata(path)?;
    if metadata.len() > 1024 * 1024 {
        return Err(SpecError::Validation(
            "specification exceeds the 1 MiB size limit".to_string(),
        ));
    }
    validate_and_parse(&fs::read_to_string(path)?)
}

#[derive(Clone, Copy)]
pub enum ScaffoldTargets {
    Frontend,
    Backend,
    FrontendAndBackend,
}

pub fn example_spec(project_name: &str) -> Result<String, toml::ser::Error> {
    example_spec_for_targets(project_name, ScaffoldTargets::FrontendAndBackend)
}

pub fn example_spec_for_targets(
    project_name: &str,
    selection: ScaffoldTargets,
) -> Result<String, toml::ser::Error> {
    let mut project = toml::map::Map::new();
    project.insert(
        "name".to_string(),
        toml::Value::String(project_name.to_string()),
    );
    project.insert(
        "mode".to_string(),
        toml::Value::String("scaffold".to_string()),
    );

    let mut targets = toml::map::Map::new();
    if matches!(
        selection,
        ScaffoldTargets::Frontend | ScaffoldTargets::FrontendAndBackend
    ) {
        let mut frontend = toml::map::Map::new();
        frontend.insert(
            "language".to_string(),
            toml::Value::String("typescript".to_string()),
        );
        frontend.insert(
            "framework".to_string(),
            toml::Value::String("react".to_string()),
        );
        frontend.insert(
            "platform".to_string(),
            toml::Value::String("web".to_string()),
        );
        targets.insert("frontend".to_string(), toml::Value::Table(frontend));
    }
    if matches!(
        selection,
        ScaffoldTargets::Backend | ScaffoldTargets::FrontendAndBackend
    ) {
        let mut backend = toml::map::Map::new();
        backend.insert(
            "language".to_string(),
            toml::Value::String("python".to_string()),
        );
        backend.insert(
            "framework".to_string(),
            toml::Value::String("fastapi".to_string()),
        );
        backend.insert(
            "platform".to_string(),
            toml::Value::String("server".to_string()),
        );
        targets.insert("backend".to_string(), toml::Value::Table(backend));
    }

    let mut output = toml::map::Map::new();
    output.insert(
        "strategy".to_string(),
        toml::Value::String("new-directory".to_string()),
    );

    let mut root = toml::map::Map::new();
    root.insert("schema_version".to_string(), toml::Value::Integer(1));
    root.insert("project".to_string(), toml::Value::Table(project));
    root.insert("targets".to_string(), toml::Value::Table(targets));
    root.insert("output".to_string(), toml::Value::Table(output));
    toml::to_string_pretty(&toml::Value::Table(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"
schema_version = 1

[project]
name = "sample"
mode = "scaffold"

[targets.frontend]
language = "typescript"
framework = "react"
platform = "web"

[output]
strategy = "new-directory"
"#;

    #[test]
    fn validates_versioned_spec_and_preserves_target_details() {
        let spec = validate_and_parse(VALID).unwrap();
        assert_eq!(spec.project_name, "sample");
        assert_eq!(spec.targets["frontend"].framework.as_deref(), Some("react"));
    }

    #[test]
    fn rejects_unknown_keys_roles_and_control_characters() {
        assert!(validate_and_parse(&VALID.replace(
            "schema_version = 1",
            "schema_version = 1\nunexpected = true"
        ))
        .is_err());
        assert!(validate_and_parse(&VALID.replace("frontend", "mystery")).is_err());
        assert!(
            validate_and_parse(&VALID.replace("name = \"sample\"", "name = \"bad\\nname\""))
                .is_err()
        );
    }

    #[test]
    fn example_spec_includes_only_selected_targets() {
        let frontend = validate_and_parse(
            &example_spec_for_targets("sample", ScaffoldTargets::Frontend).unwrap(),
        )
        .unwrap();
        assert_eq!(
            frontend
                .targets
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["frontend"]
        );

        let backend = validate_and_parse(
            &example_spec_for_targets("sample", ScaffoldTargets::Backend).unwrap(),
        )
        .unwrap();
        assert_eq!(
            backend
                .targets
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["backend"]
        );

        let both = validate_and_parse(&example_spec("sample").unwrap()).unwrap();
        assert_eq!(
            both.targets.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["backend", "frontend"]
        );
    }
}
